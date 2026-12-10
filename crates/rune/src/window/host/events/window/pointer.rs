//! Pointer and gesture input: moves, buttons, touches, wheel and magnify, and the drag-out they start.

use super::*;
use super::cursor_moved_physical_core;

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

    pub(super) fn on_wheel(&mut self, delta: winit::event::MouseScrollDelta, phase: winit::event::TouchPhase) {
        let Some(l) = self.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        if matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_))
            && let Some(pacing) = &mut l.native.pacing
        {
            let active = matches!(phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved);
            pacing.note_precise_scroll(crate::time::now(), active);
        }
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        let (phase, cancelled) = gesture_step(phase);
        if app.has_pointer_map() && app.rt().pointer_left() {
            match phase {
                crate::GesturePhase::Began => app.rt_mut().wheel_began(),
                crate::GesturePhase::Ended if cancelled => app.rt_mut().wheel_cancelled(),
                crate::GesturePhase::Ended => app.rt_mut().wheel_ended(),
                crate::GesturePhase::Moved => return,
            }
        } else {
            host_events::wheel_step(app.rt_mut(), delta, phase, cancelled, scale, self.mods);
        }
        l.request_redraw();
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
    }

    pub(super) fn on_pinch(&mut self, delta: f64, phase: winit::event::TouchPhase) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (phase, cancelled) = gesture_step(phase);
        if host_events::magnify(app.rt_mut(), delta, phase, cancelled) {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    pub(super) fn on_rotation(&mut self, delta: f32, phase: winit::event::TouchPhase) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (phase, cancelled) = gesture_step(phase);
        if host_events::rotate(app.rt_mut(), delta, phase, cancelled) {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    pub(super) fn on_double_tap(&mut self) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        if host_events::smart_magnify(app.rt_mut()) {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    #[cfg(target_os = "windows")]
    fn dispatch_dm_steps(
        &mut self,
        steps: Vec<crate::platform::win32::direct_manipulation::GestureStep>,
        scale: f32,
    ) -> bool {
        use crate::platform::win32::direct_manipulation::GestureStep;
        let mods = map_mods(self.mods);
        let app = &mut *self.app;
        let mut dispatched = false;
        for step in steps {
            match step {
                GestureStep::Wheel { dx_px, dy_px, phase, momentum, cancelled } => {
                    if app.has_pointer_map() && app.rt().pointer_left() {
                        match phase {
                            crate::GesturePhase::Began => { app.rt_mut().wheel_began(); dispatched = true; }
                            crate::GesturePhase::Ended if cancelled => { app.rt_mut().wheel_cancelled(); dispatched = true; }
                            crate::GesturePhase::Ended => { app.rt_mut().wheel_ended(); dispatched = true; }
                            crate::GesturePhase::Moved => {}
                        }
                    } else if host_events::wheel_precise_step(
                        app.rt_mut(), dx_px, dy_px, phase, momentum, cancelled, scale, mods,
                    ) != host_events::WheelOutcome::Ignored
                    {
                        dispatched = true;
                    }
                }
                GestureStep::Pinch { delta, phase, cancelled } => {
                    if host_events::magnify(app.rt_mut(), delta, phase, cancelled) {
                        dispatched = true;
                    }
                }
            }
        }
        dispatched
    }

    /// Polls Windows `IDirectManipulation` right before a frame paints and dispatches queued
    /// scroll/inertia or pinch steps. Returns `true` while another frame-paced poll is needed.
    #[cfg(target_os = "windows")]
    pub(in crate::window) fn flush_direct_manipulation(&mut self) -> bool {
        if self.has_window_script() || self.poll_gpu_loss() {
            return false;
        }
        let (steps, scale, keep_polling) = {
            let Some(l) = self.win.as_ref() else { return false };
            let Some(dm) = l.native.direct_manipulation.as_ref() else { return false };
            if !dm.should_poll() {
                return false;
            }
            let (steps, keep_polling) = dm.poll();
            (steps, l.window.scale_factor() as f32, keep_polling)
        };
        if !steps.is_empty() {
            crate::marks::first_input("touchpad");
            self.sighted();
            if let Some(l) = self.win.as_mut() {
                l.timer_frame.no_longer_quiet();
                if steps.iter().all(|s| matches!(s, crate::platform::win32::direct_manipulation::GestureStep::Wheel { .. })) {
                    l.loop_frame.touched_wheel();
                } else {
                    l.loop_frame.touched();
                }
            }
            if self.dispatch_dm_steps(steps, scale) {
                self.reset_frame_hold();
            }
        }
        keep_polling
    }

    /// Requests a redraw on `about_to_wait` when `DM_POINTERHITTEST` claimed a touchpad contact.
    #[cfg(target_os = "windows")]
    pub(in crate::window) fn wake_direct_manipulation_if_pending(&mut self) {
        if self.has_window_script() || self.poll_gpu_loss() {
            return;
        }
        if let Some(l) = self.win.as_ref()
            && let Some(dm) = l.native.direct_manipulation.as_ref()
            && dm.take_wake()
        {
            l.request_redraw();
        }
    }

    /// Stops any active Windows `IDirectManipulation` gesture (e.g. focus loss or minimize) and
    /// delivers cancelled `Ended` phase markers so handlers never see a dangling `Began`.
    #[cfg(target_os = "windows")]
    pub(in crate::window) fn cancel_direct_manipulation(&mut self) {
        let (steps, scale) = {
            let Some(l) = self.win.as_ref() else { return };
            let Some(dm) = l.native.direct_manipulation.as_ref() else { return };
            (dm.cancel(), l.window.scale_factor() as f32)
        };
        if !steps.is_empty() && self.dispatch_dm_steps(steps, scale)
            && let Some(l) = self.win.as_ref()
        {
            l.request_redraw();
        }
    }

    /// Whether a `WindowEvent::CursorMoved` for this window is a pure hover move safe to coalesce
    /// within the current event-loop turn. Never coalesces during active captures, held buttons,
    /// drags, selections, pointer lock, touch, window scripts, `on_window_event` hooks, or
    /// Windows promoted touch/pen messages.
    pub(in crate::window) fn can_coalesce_hover(&self) -> bool {
        if self.life.finished() || self.gpu_loss_failed() || self.win.is_none() || self.app.has_window_event() {
            return false;
        }
        #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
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

    pub(in crate::window) fn host_app_drag_screen(
        &self,
        pos: winit::dpi::PhysicalPosition<f64>,
    ) -> Option<crate::window::app_drag::AppDragScreenPoint> {
        let rt = self.app.rt();
        let s = rt.input_scale();
        let (x, y) = (pos.x as f32 / s, pos.y as f32 / s);
        let screen = rt.app_drag_screen_point(x, y)?;
        let os_top = self.query_os_top_window(screen, (x * rt.zoom(), y * rt.zoom()));
        Some(crate::window::app_drag::AppDragScreenPoint { screen, os_top })
    }

    pub(in crate::window) fn host_app_drag_last_screen(
        &self,
    ) -> Option<crate::window::app_drag::AppDragScreenPoint> {
        let rt = self.app.rt();
        #[cfg(target_os = "windows")]
        let (x, y) = if let Some(l) = self.win.as_ref()
            && let Some((px, py)) = crate::platform::win32::press_point::current(&l.window)
        {
            let s = rt.input_scale();
            (px as f32 / s, py as f32 / s)
        } else {
            rt.pointer()?
        };
        #[cfg(not(target_os = "windows"))]
        let (x, y) = rt.pointer()?;
        let screen = rt.app_drag_screen_point(x, y)?;
        let os_top = self.query_os_top_window(screen, (x * rt.zoom(), y * rt.zoom()));
        Some(crate::window::app_drag::AppDragScreenPoint { screen, os_top })
    }

    fn query_os_top_window(
        &self,
        screen: (i32, i32),
        local_pt: (f32, f32),
    ) -> crate::window::app_drag::OsTopWindow {
        #[cfg(target_os = "windows")]
        {
            let _ = local_pt;
            match crate::platform::win32::top_window_at(screen.0, screen.1) {
                Some(hwnd) => crate::window::app_drag::OsTopWindow::Window(hwnd),
                None => crate::window::app_drag::OsTopWindow::None,
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = screen;
            let Some(l) = self.win.as_ref() else {
                return crate::window::app_drag::OsTopWindow::Unsupported;
            };
            crate::platform::macos::top_window_at_local_point(
                &l.window,
                (f64::from(local_pt.0), f64::from(local_pt.1)),
            )
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let _ = (screen, local_pt);
            crate::window::app_drag::OsTopWindow::Unsupported
        }
    }

    pub(in crate::window) fn host_app_drag_target_candidate(
        &self,
        slot: usize,
        sx: i32,
        sy: i32,
    ) -> Option<crate::window::app_drag::DragTargetCandidate> {
        if self.life.finished() {
            return None;
        }
        let win = self.win.as_ref()?;
        let click_through = self.native_handle.native.click_through.load(std::sync::atomic::Ordering::Acquire);
        let concealed = self.native_handle.native.concealed.load(std::sync::atomic::Ordering::Acquire);
        let visible = crate::window::app_drag::drag_target_visible(
            self.life.shown(),
            win.is_minimized_native(),
            click_through,
            concealed,
        );
        let contains_point = visible && self.app.rt().window_point_from_screen(sx, sy).is_some();
        Some(crate::window::app_drag::DragTargetCandidate {
            slot,
            native_id: native_window_id(&win.window),
            visible,
            always_on_top: self.options.always_on_top,
            contains_point,
        })
    }

    pub(in crate::window) fn host_deliver_cross_window_app_drag(
        &mut self,
        sx: i32,
        sy: i32,
        release: bool,
    ) -> bool {
        let click_through = self.native_handle.native.click_through.load(std::sync::atomic::Ordering::Acquire);
        let concealed = self.native_handle.native.concealed.load(std::sync::atomic::Ordering::Acquire);
        if !crate::window::app_drag::drag_target_visible(
            self.life.shown(),
            self.win.as_ref().is_none_or(Win::is_minimized_native),
            click_through,
            concealed,
        ) {
            return false;
        }
        if let Some((ox, oy)) = self.app.rt().window_point_from_screen(sx, sy) {
            if release {
                self.app.pointer_up(ox, oy);
            } else {
                self.app.pointer_move(ox, oy);
            }
            if let Some(w) = self.shown_win() { w.request_redraw(); }
            return true;
        }
        false
    }

    pub(in crate::window) fn host_clear_cross_window_app_drag_hover(&mut self) {
        if self.app.rt().has_app_drag_hover() || self.app.rt().drag_edge_scroll_active() {
            self.app.rt_mut().pointer_leave();
            if let Some(w) = self.shown_win() { w.request_redraw(); }
        }
    }

    pub(in crate::window) fn host_track_covered_app_drag_move(
        &mut self,
        pos: winit::dpi::PhysicalPosition<f64>,
    ) {
        let rt = self.app.rt_mut();
        let s = rt.input_scale();
        if rt.track_covered_app_drag_move(pos.x as f32 / s, pos.y as f32 / s)
            && let Some(w) = self.shown_win()
        {
            w.request_redraw();
        }
    }

    pub(in crate::window) fn host_handoff_app_drag_to_os(
        &mut self,
        pos: winit::dpi::PhysicalPosition<f64>,
    ) -> bool {
        let s = self.app.rt().input_scale();
        if !self.app.handoff_app_drag_to_drag_out(pos.x as f32 / s, pos.y as f32 / s) {
            return false;
        }
        self.control_click = false;
        self.start_pending_drag_out();
        self.reset_frame_hold();
        if let Some(w) = self.shown_win() {
            w.request_redraw();
        }
        true
    }

    pub(in crate::window) fn host_note_app_drag_in_app(&mut self) {
        self.app.rt_mut().reset_app_drag_outside_handoff();
    }

    /// Starts any armed OS drag-out session (from threshold crossing, window-exit handoff, or
    /// explicit [`Tx::handoff_drag_out`](crate::Tx::handoff_drag_out)) on this window.
    pub(in crate::window::host) fn start_pending_drag_out(&mut self) {
        let Some(start) = self.app.rt_mut().take_drag_out() else { return };
        if let Some(l) = self.win.as_mut() {
            let scale = l.window.scale_factor() as f32;
            begin_host_drag_out(self.gpu.as_ref(), l, self.app.rt(), &self.native_handle, scale, start);
        } else {
            self.app.rt().drag_end_sink().borrow_mut().push((start.path, crate::DragOutcome::Cancelled));
        }
    }

    pub(in crate::window) fn host_finish_covered_app_drag_release(
        &mut self,
        outside: bool,
        screen: Option<(i32, i32)>,
    ) -> bool {
        self.control_click = false;
        if !self.app.rt_mut().finish_covered_app_drag_release(outside, screen) {
            return false;
        }
        self.reset_frame_hold();
        if let Some(w) = self.shown_win() {
            w.request_redraw();
        }
        true
    }

    pub(in crate::window) fn host_wake_if_app_drag_pending(&mut self) {
        if self.app.rt().has_app_drag_pending() && let Some(w) = self.shown_win() {
            w.request_redraw();
        }
    }
}

/// Starts an armed OS drag-out session from a pointer or touch move event.
fn begin_host_drag_out(
    gpu: Option<&(std::sync::Arc<crate::render::Gpu>, crate::render::Renderer)>,
    l: &mut crate::window::surface::Win,
    rt: &crate::runtime::RuntimeCore,
    native_handle: &crate::window::handle::WindowHandle,
    scale: f32,
    start: crate::drag_out::DragOutStart,
) {
    let source = gpu.map(|(gpu, renderer)| crate::drag_out::SnapshotSource {
        gpu, renderer, size: (l.config.width, l.config.height), scale,
    });
    let handle = native_handle.clone();
    crate::drag_out::begin_from(&l.window, rt, start, source, move || handle.send(WakeEvent::App));
    l.apply_cursor_core(rt, false);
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

fn native_window_id(window: &Window) -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        crate::platform::win32::hwnd(window)
            .map(|h| h as usize as u64)
            .filter(|&h| h != 0)
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::window_number(window)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = window;
        None
    }
}
