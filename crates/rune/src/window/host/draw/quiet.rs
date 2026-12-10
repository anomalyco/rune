//! Step-before-acquire (`Gate::QuietTimer`) frame helpers for resting timers and untouched
//! `DisplayTick` wakes (`WindowFrame`), shared with `draw/frame.rs`.

use super::*;

/// A loop-only step for the frame presented at `at` (`Runtime::loop_step`): the instances it
/// wrote and the seconds it stepped, or why it takes an ordinary frame. The frame clock takes
/// the step only when the runtime does.
pub(super) fn loop_step(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
) -> Result<(Vec<u32>, f64), &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    let patched = rt.loop_step(dt)?;
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok((patched, dt))
}

impl WindowFrame<'_> {
    pub(super) fn select_quiet_or_draw(
        &mut self,
        untouched: bool,
        app_wake_pending: bool,
        native_blocking: bool,
        window_frame_pending: bool,
        frame_moving: bool,
    ) -> Gate {
        #[cfg(not(target_os = "macos"))]
        let _ = native_blocking;
        let (Some(l), Some((_, renderer))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return Gate::Skip;
        };
        let hidden = self.state.hidden;
        let live_resize = self.state.live_resize;
        // Only a timer woke the resting window, or an untouched `DisplayTick` arrived with no new
        // input/app work: step before acquiring a drawable so an unchanged tick (0 px movement)
        // never calls `nextDrawable()` or presents a duplicate frame.
        let quiet_timer = l.timer_frame.take_quiet() && Presented::is_valid(&l.presented);
        let rt = self.host.app.rt();
        let quiet_tick = !quiet_timer
            && self.from_display_tick
            && untouched
            && !app_wake_pending
            && !rt.has_pending_input()
            && !rt.stale()
            && !rt.live_pending()
            && !self.host.app.compositor_animating()
            && !self.host.inspect.virtual_clock_enabled()
            && Presented::has_shown(&l.presented);
        let quiet = (quiet_timer || quiet_tick)
            && !hidden
            && !live_resize
            && !self.host.app.compositor_draws_own()
            && self.host.trace.is_none()
            && self.host.args.trace.is_none()
            && rt.live_visible()
            && !window_frame_pending
            && !frame_moving
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_after_presented()
            && renderer.srgb_blend() == rt.srgb_blend();
        #[cfg(target_os = "macos")]
        let quiet = quiet && !native_blocking;
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let quiet = quiet && !l.native.materials.native();
        if quiet {
            self.state.quiet_tick = quiet_tick;
            #[cfg(target_os = "macos")]
            l.set_live_resize(false);
            l.backoff_step(BackoffEvent::Lapsed);
            #[cfg(target_os = "macos")]
            {
                let nd = Self::wants_native_dot_cycles(
                    self.state.hidden,
                    self.host.app.rt(),
                    self.host.trace.is_some() || self.host.args.trace.is_some(),
                );
                let p = &mut self.host.app.rt_mut().paint;
                p.set_native_materials(l.native.materials.native());
                p.set_native_dot_cycles(nd);
            }
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            {
                self.host.app.rt_mut().paint.set_windows_acrylic_materials(l.native.materials.native());
            }
            if self.host.frame_reports.wanted() {
                self.host.frame_reports.set_refresh(display_hz(l));
            }
            Gate::QuietTimer
        } else {
            #[cfg(target_os = "macos")]
            if self.state.deferred && l.native.pacing.is_some() {
                let _dl = StageGuard::enter(FrameStage::DisplayLink);
                crate::platform::display_link::DisplayLink::start_deferred_slot(&mut l.native.pacing, &l.window);
            }
            Gate::Draw
        }
    }

    pub(super) fn run_step_quiet(&mut self) -> StepInfo {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.host.frame_reports.latch_input();
        let now = crate::time::now();
        self.state.now = Some(now);
        self.host.app.rt_mut().host.window_resting = true;
        let at = self.state.target.unwrap_or(now);
        #[cfg(target_os = "macos")]
        {
            self.state.frame_time = Some(at);
        }
        if self.host.flush_edr_for_frame() {
            self.state.only_loops = false;
        }
        let (animating, dt) = crate::runtime::RuntimeCore::with_passive_shape_mode_in(
            self,
            |h| h.host.app.rt_mut(),
            crate::el::PassiveShapeMode::Hold,
            |h| {
                // Skip loop_step when a passive shape is dirty so clock_advance updates scene loop
                // poses before on_quiet_will_draw repaints in Live mode (avoids 1-frame stale pose).
                let use_loop = h.state.only_loops && !h.host.app.rt().has_dirty_versioned_shape();
                let step = if use_loop { loop_step(&mut h.host.clock, h.host.app.rt_mut(), at) } else { Err("") };
                match step {
                    Ok((patched, dt)) => {
                        h.state.ran_loop_step = true;
                        if !patched.is_empty() {
                            h.state.looped = Some(patched);
                        }
                        (h.host.app.rt().animating, dt)
                    }
                    Err(why) => {
                        if !why.is_empty() {
                            h.state.profile.set_loop_why(why);
                        }
                        h.host.app.clock_advance(&mut h.host.clock, at, false)
                    }
                }
            },
        );
        self.state.profile.take_loop_check(self.host.app.rt_mut());
        self.host.ensure_edr_observer();
        let _ = self.host.poll_gpu_loss();
        self.state.quiet_step = Some(now.elapsed());
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: self.state.target }
    }

    pub(super) fn check_unchanged(&mut self, info: &StepInfo) -> bool {
        let (Some(l), Some((_, renderer))) = (self.host.win.as_ref(), self.host.gpu.as_ref()) else {
            return false;
        };
        #[cfg(x11)]
        if l.has_pending_surface_resize() {
            return false;
        }
        #[cfg(target_os = "windows")]
        if l.native.video_layers.needs_frame() {
            return false;
        }
        let now = self.state.now.unwrap_or_else(crate::time::now);
        #[cfg(target_os = "macos")]
        let next_tick = if self.state.deferred {
            l.native.pacing.as_ref().map(|p| p.tick_after(now))
        } else {
            l.next_tick(now)
        };
        #[cfg(not(target_os = "macos"))]
        let next_tick = l.next_tick(now);
        self.state.looped.is_none()
            && !self.host.app.rt().has_uncomposited_retained_frame()
            && renderer.srgb_blend() == self.host.app.rt().srgb_blend()
            && l.presented.as_ref().is_some_and(|p| {
                if self.state.quiet_tick {
                    p.unchanged_tick_core(self.host.app.rt(), &l.config)
                } else {
                    p.unchanged_core(self.host.app.rt(), &l.config, info.animating, next_tick)
                }
            })
    }

    pub(super) fn handle_unchanged(&mut self, info: &StepInfo) {
        let menu_scheme = self.host.effective_menu_scheme();
        let Some(l) = self.host.win.as_mut() else { return };
        sync_platform_core(
            l,
            self.host.app.rt_mut(),
            &mut self.host.secure_input,
            &mut self.host.ime,
            self.host.ime_waits,
            &self.host.clipboard,
            menu_scheme,
        );
        crate::haptics::flush_live(self.host.app.rt_mut(), !self.state.hidden);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.host.sync_wayland_drop();
        let now = self.state.now.unwrap_or_else(crate::time::now);
        let window_moving = self.host.window_motion_moving();
        let composed = self.host.app.compositor_draws_own();
        let Some(l) = self.host.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        if self.from_display_tick {
            l.redraw_step(RedrawEvent::DrewOutsidePaint);
        }
        let mut settled_idle = false;
        let pacing_moving = if self.state.quiet_tick {
            #[cfg(target_os = "macos")]
            l.unclaim_pacing();
            let next_tick = l.next_tick(now).filter(|_| !self.state.hidden);
            let rt = self.host.app.rt();
            let keep_active = info.animating
                || rt.wheel_gesture_active()
                || rt.retained_present_animating()
                || window_moving
                || crate::window::surface::pacing::timer_wants_frame_core(rt, next_tick);
            if !keep_active {
                #[cfg(target_os = "macos")]
                l.coast_pacing();
                #[cfg(not(target_os = "macos"))]
                l.stop_pacing();
                if !composed && !rt.stale() {
                    crate::window::Presented::mark_valid(&mut l.presented);
                    self.host.idle = true;
                    settled_idle = true;
                }
            }
            keep_active
        } else {
            // When `deferred` is true, the link was already `Stopped` or `Coasting`: leave a
            // coasting countdown running without aborting or extending it.
            #[cfg(target_os = "macos")]
            if !self.state.deferred {
                l.stop_pacing();
            }
            #[cfg(not(target_os = "macos"))]
            l.stop_pacing();
            false
        };
        #[cfg(not(target_os = "macos"))]
        let _ = settled_idle;
        #[cfg(target_os = "macos")]
        if settled_idle {
            self.settle_launch_drawables(now);
        }
        if let Some(l) = self.host.win.as_ref() {
            self.host.meter.set_pacing(l.pacing_state(pacing_moving));
        }
        self.state.frame_scope.end();
        self.host.frame_reports.unchanged(self.state.target);
    }

    pub(super) fn prepare_quiet_draw(&mut self) {
        if self.host.app.rt().has_dirty_versioned_shape() {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
            let started = crate::time::now();
            if self.host.app.rt_mut().repaint_dirty_versioned_shapes() {
                self.state.looped = None;
                self.state.ran_loop_step = false;
            }
            if let Some(prev) = self.state.quiet_step.as_mut() {
                *prev = prev.saturating_add(started.elapsed());
            }
        }
        let _ = self.host.app.rt_mut().take_urgent_frame();
        let _ = self.host.app.rt_mut().take_hold_frame();
        // Clear pre-acquire timestamp so `acquire()` stamps a post-acquire `now` without leaking
        // `DisplayLink` or `Acquire` waits into `update_ms` / `encode_ms`.
        self.state.now = None;
        // It draws: the link starts, and still says draw at once.
        #[cfg(target_os = "macos")]
        if self.state.deferred && let Some(l) = self.host.win.as_mut() && l.native.pacing.is_some() {
            let _dl = StageGuard::enter(FrameStage::DisplayLink);
            crate::platform::display_link::DisplayLink::start_deferred_slot(&mut l.native.pacing, &l.window);
        }
        crate::marks::mark_once(&FIRST_BUILD, "frame.first.build");
    }
}