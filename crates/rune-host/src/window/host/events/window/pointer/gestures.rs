use super::{DriverBridge, Host, gesture_step, host_events};
#[cfg(target_os = "windows")]
use super::map_mods;

impl Host {
    #[doc(hidden)] pub fn on_wheel(
        &mut self,
        delta: winit::event::MouseScrollDelta,
        phase: winit::event::TouchPhase,
        source: winit::event::MouseScrollSource,
        inverted: Option<bool>,
        momentum: Option<bool>,
    ) {
        let Some(l) = self.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        let wheel_now = crate::time::now();
        #[cfg(target_os = "macos")]
        {
            self.app.rt_mut().set_host_trackpad_momentum(true);
            if matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_))
                && let Some(pacing) = &mut l.native.pacing
            {
                let active = matches!(phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved);
                pacing.note_precise_scroll(wheel_now, active);
            }
        }
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        let (phase, cancelled) = gesture_step(phase);
        // Focus loss clears the tracked pointer; sample it once on an active wheel event (matching
        // the button-press path) so scrolling works after switching back with the keyboard.
        if phase != crate::GesturePhase::Ended
            && app.rt().pointer().is_none()
            && !(app.has_pointer_map() && app.rt().pointer_left())
            && let Some((wx, wy)) = crate::input::drop_pointer::DropPointer::sample_window_once(&l.window)
            && let Some((x, y)) = app.map_window_point(wx, wy)
        {
            app.pointer_move(x, y);
        }
        if app.has_pointer_map() && app.rt().pointer_left() {
            match phase {
                crate::GesturePhase::Began => app.rt_mut().wheel_began_with_momentum(momentum),
                crate::GesturePhase::Ended if cancelled => app.rt_mut().wheel_cancelled(),
                crate::GesturePhase::Ended => app.rt_mut().wheel_ended(),
                crate::GesturePhase::Moved => return,
            }
        } else {
            host_events::wheel_step_with_meta(app.rt_mut(), delta, source, phase, cancelled, scale, self.mods, inverted, momentum);
        }
        #[cfg(target_os = "windows")]
        if l.native.tooltip.is_initialized() && !app.rt().has_visible_help() {
            l.native.tooltip.hide();
        }
        #[cfg(target_os = "macos")]
        if let Some(pacing) = &mut l.native.pacing {
            use crate::platform::display_link_machine::{UnphasedScrollAction, classify_unphased_scroll};
            let (is_pixel, dx, dy) = match delta {
                winit::event::MouseScrollDelta::PixelDelta(p) => (true, p.x, p.y),
                winit::event::MouseScrollDelta::LineDelta(x, y) => (false, f64::from(x), f64::from(y)),
            };
            let boundary = matches!(phase, crate::GesturePhase::Began | crate::GesturePhase::Ended);
            match classify_unphased_scroll(is_pixel, dx, dy, boundary, app.rt().wheel_gesture_active()) {
                UnphasedScrollAction::Hold => pacing.note_unphased_precise_scroll(wheel_now),
                UnphasedScrollAction::Clear => pacing.clear_unphased_precise_scroll(),
                UnphasedScrollAction::Ignore => {}
            }
        }
        l.request_redraw();
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
    }

    #[doc(hidden)] pub fn on_pinch(&mut self, delta: f64, phase: winit::event::TouchPhase) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (phase, cancelled) = gesture_step(phase);
        if host_events::magnify(app.rt_mut(), delta, phase, cancelled) {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    #[doc(hidden)] pub fn on_rotation(&mut self, delta: f32, phase: winit::event::TouchPhase) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (phase, cancelled) = gesture_step(phase);
        if host_events::rotate(app.rt_mut(), delta, phase, cancelled) {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    #[doc(hidden)] pub fn on_double_tap(&mut self) {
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
                            crate::GesturePhase::Began => { app.rt_mut().wheel_began_with_momentum(Some(momentum)); dispatched = true; }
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
    #[doc(hidden)] pub fn flush_direct_manipulation(&mut self) -> bool {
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
                let mut pace = l.native.settle_pace.get();
                if pace.unchanged_cooldown_until.is_some() {
                    pace.clear_unchanged_cooldown();
                    l.native.settle_pace.set(pace);
                }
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
            if let Some(l) = self.win.as_mut()
                && l.native.tooltip.is_initialized()
                && !self.app.rt().has_visible_help()
            {
                l.native.tooltip.hide();
            }
        }
        keep_polling
    }

    /// Requests a redraw on `about_to_wait` when `DM_POINTERHITTEST` claimed a touchpad contact.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn wake_direct_manipulation_if_pending(&mut self) {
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
    #[doc(hidden)] pub fn cancel_direct_manipulation(&mut self) {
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
}
