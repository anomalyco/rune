use super::{DriverBridge, Host, gesture_step, host_events};
#[cfg(target_os = "windows")]
use super::map_mods;

/// Dispatches one wheel step into the runtime, sampling the window pointer once after focus loss.
/// Returns `false` when a `Moved` step was ignored because the mapped pointer left the window.
#[allow(clippy::too_many_arguments)]
fn dispatch_wheel_step(
    app: &mut dyn crate::window::host::WindowApp,
    window: &winit::window::Window,
    delta: winit::event::MouseScrollDelta,
    source: winit::event::MouseScrollSource,
    phase: crate::GesturePhase,
    cancelled: bool,
    mods: winit::keyboard::ModifiersState,
    inverted: Option<bool>,
    momentum: Option<bool>,
) -> bool {
    let scale = window.scale_factor() as f32;
    // Focus loss clears the tracked pointer; sample it once on an active wheel event (matching
    // the button-press path) so scrolling works after switching back with the keyboard.
    if phase != crate::GesturePhase::Ended
        && app.rt().pointer().is_none()
        && !(app.has_pointer_map() && app.rt().pointer_left())
        && let Some((wx, wy)) = crate::input::drop_pointer::DropPointer::sample_window_once(window)
        && let Some((x, y)) = app.map_window_point(wx, wy)
    {
        app.pointer_move(x, y);
    }
    if app.has_pointer_map() && app.rt().pointer_left() {
        match phase {
            crate::GesturePhase::Began => app.rt_mut().wheel_began_with_momentum(momentum),
            crate::GesturePhase::Ended if cancelled => app.rt_mut().wheel_cancelled(),
            crate::GesturePhase::Ended => app.rt_mut().wheel_ended(),
            crate::GesturePhase::Moved => return false,
        }
    } else {
        host_events::wheel_step_with_meta(app.rt_mut(), delta, source, phase, cancelled, scale, mods, inverted, momentum);
    }
    true
}

#[cfg(target_os = "macos")]
fn dispatch_paced_momentum_steps(
    app: &mut dyn crate::window::host::WindowApp,
    window: &winit::window::Window,
    steps: crate::input::momentum_pace::PacedSteps<crate::window::surface::native::MomentumWheelMeta>,
) -> (bool, bool) {
    let mut dispatched = false;
    let mut ended = false;
    for step in steps {
        let _input = crate::input::time::scope(Some(step.stamped));
        let delta = winit::event::MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(step.dx, step.dy));
        if dispatch_wheel_step(
            app,
            window,
            delta,
            step.meta.source,
            step.phase,
            step.cancelled,
            step.meta.mods,
            step.meta.inverted,
            Some(true),
        ) {
            dispatched = true;
        }
        if step.phase == crate::GesturePhase::Ended {
            ended = true;
        }
    }
    (dispatched, ended)
}

impl Host {
    #[doc(hidden)] pub fn on_wheel(
        &mut self,
        delta: winit::event::MouseScrollDelta,
        phase: winit::event::TouchPhase,
        source: winit::event::MouseScrollSource,
        inverted: Option<bool>,
        momentum: Option<bool>,
    ) {
        #[cfg(target_os = "macos")]
        let bypass_pace = self.has_window_script() || self.virtual_clock_enabled();
        let Some(l) = self.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        let wheel_now = crate::time::now();
        let (phase, cancelled) = gesture_step(phase);
        #[cfg(target_os = "macos")]
        {
            use crate::input::momentum_pace::{MomentumReport, PushOutcome, supports_refresh_period};
            use crate::window::surface::native::MomentumWheelMeta;

            self.app.rt_mut().set_host_trackpad_momentum(true);
            let pace_period = if !bypass_pace && !l.native.mode.cpu_draws() {
                l.native
                    .pacing
                    .as_ref()
                    .map(|p| p.effective_period_at(wheel_now))
                    .filter(|&p| supports_refresh_period(p))
            } else {
                None
            };
            if momentum == Some(true)
                && let winit::event::MouseScrollDelta::PixelDelta(p) = delta
                && p.x.is_finite()
                && p.y.is_finite()
                && let Some(period) = pace_period
            {
                let stamped = crate::input::time::current().unwrap_or(wheel_now);
                let report = MomentumReport {
                    dx: p.x,
                    dy: p.y,
                    phase,
                    cancelled,
                    stamped,
                    heard: wheel_now,
                    meta: MomentumWheelMeta {
                        source,
                        inverted,
                        mods: self.mods,
                    },
                };
                match l.native.momentum_pace.push(report, period) {
                    PushOutcome::Queued(immediate) => {
                        let _ = dispatch_paced_momentum_steps(&mut *self.app, &l.window, immediate);
                        let active = l.native.momentum_pace.is_active();
                        if let Some(pacing) = &mut l.native.pacing {
                            pacing.note_precise_scroll(wheel_now, active);
                            pacing.set_momentum_glide(active);
                            pacing.clear_unphased_precise_scroll();
                        }
                        l.request_redraw();
                        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
                        return;
                    }
                    PushOutcome::Passthrough(flushed) => {
                        let _ = dispatch_paced_momentum_steps(&mut *self.app, &l.window, flushed);
                    }
                }
            } else if l.native.momentum_pace.is_active() {
                // Direct finger touch-down catches the glide where the user sees it; other
                // non-momentum or unpaced events flush the remaining tail in order.
                let finger_catch = momentum == Some(false)
                    && phase == crate::GesturePhase::Began
                    && matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_));
                let prior = if finger_catch {
                    l.native.momentum_pace.cancel()
                } else {
                    l.native.momentum_pace.flush()
                };
                let _ = dispatch_paced_momentum_steps(&mut *self.app, &l.window, prior);
                if let Some(pacing) = &mut l.native.pacing {
                    pacing.set_momentum_glide(false);
                }
            }
            if matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_))
                && let Some(pacing) = &mut l.native.pacing
            {
                let active = phase != crate::GesturePhase::Ended;
                pacing.note_precise_scroll(wheel_now, active);
            }
        }
        let app = &mut *self.app;
        if !dispatch_wheel_step(app, &l.window, delta, source, phase, cancelled, self.mods, inverted, momentum) {
            return;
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

    /// Samples and dispatches the macOS trackpad momentum slice belonging to the claimed frame.
    /// Flushes all queued deltas when `force_flush` is set (hidden or live resize) or when the
    /// display link is absent or outside the 60/120 Hz bands.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn flush_momentum_pace(
        &mut self,
        target: Option<crate::time::Instant>,
        now: crate::time::Instant,
        force_flush: bool,
    ) {
        use crate::input::momentum_pace::supports_refresh_period;
        let Some(l) = self.win.as_mut() else { return };
        if !l.native.momentum_pace.has_pending() {
            return;
        }
        let period = l.native.pacing.as_ref().map(|p| p.effective_period_at(now));
        let steps = match period {
            Some(p) if !force_flush && supports_refresh_period(p) => {
                let frame_time = target.and_then(|t| t.checked_sub(p)).unwrap_or(now);
                l.native.momentum_pace.take_frame(frame_time, p)
            }
            _ => l.native.momentum_pace.flush(),
        };
        let active = l.native.momentum_pace.is_active();
        if !steps.is_empty() {
            let (dispatched, ended) = dispatch_paced_momentum_steps(&mut *self.app, &l.window, steps);
            if dispatched {
                l.timer_frame.no_longer_quiet();
                l.loop_frame.touched_wheel();
            }
            if let Some(pacing) = &mut l.native.pacing {
                pacing.set_momentum_glide(active);
                if ended {
                    pacing.note_precise_scroll(now, false);
                }
            }
        } else if !active && let Some(pacing) = &mut l.native.pacing {
            pacing.set_momentum_glide(false);
        }
    }

    /// Immediately flushes any buffered macOS trackpad momentum deltas in order (e.g. on focus
    /// loss, occlusion, or an intervening gesture).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn drain_momentum_pace(&mut self) {
        let Some(l) = self.win.as_mut() else { return };
        if !l.native.momentum_pace.is_active() {
            return;
        }
        let steps = l.native.momentum_pace.flush();
        let (dispatched, ended) = dispatch_paced_momentum_steps(&mut *self.app, &l.window, steps);
        if let Some(pacing) = &mut l.native.pacing {
            pacing.set_momentum_glide(false);
            if ended {
                pacing.note_precise_scroll(crate::time::now(), false);
            }
        }
        if dispatched {
            l.timer_frame.no_longer_quiet();
            l.loop_frame.touched_wheel();
        }
    }

    /// Drops any unshown draining macOS momentum tail when a mouse button is pressed so the click
    /// lands on what is currently displayed.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn stop_draining_momentum_pace(&mut self) {
        let Some(l) = self.win.as_mut() else { return };
        if !l.native.momentum_pace.is_active() {
            return;
        }
        let steps = l.native.momentum_pace.stop_if_draining();
        let (_, ended) = dispatch_paced_momentum_steps(&mut *self.app, &l.window, steps);
        if !l.native.momentum_pace.is_active()
            && let Some(pacing) = &mut l.native.pacing
        {
            pacing.set_momentum_glide(false);
            if ended || !self.app.rt().wheel_gesture_active() {
                pacing.note_precise_scroll(crate::time::now(), false);
            }
        }
    }

    #[doc(hidden)] pub fn on_pinch(&mut self, delta: f64, phase: winit::event::TouchPhase) {
        #[cfg(target_os = "macos")]
        self.drain_momentum_pace();
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (phase, cancelled) = gesture_step(phase);
        if host_events::magnify(app.rt_mut(), delta, phase, cancelled) {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    #[doc(hidden)] pub fn on_rotation(&mut self, delta: f32, phase: winit::event::TouchPhase) {
        #[cfg(target_os = "macos")]
        self.drain_momentum_pace();
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (phase, cancelled) = gesture_step(phase);
        if host_events::rotate(app.rt_mut(), delta, phase, cancelled) {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    #[doc(hidden)] pub fn on_double_tap(&mut self) {
        #[cfg(target_os = "macos")]
        self.drain_momentum_pace();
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
