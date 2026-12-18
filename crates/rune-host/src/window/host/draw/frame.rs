use super::*;
use super::quiet::{loop_step_into, recycle_loop_patched_scratch, take_loop_patched_scratch};

/// Whether `WindowFrame::before_acquire` should hold `PresentFlag::live` on macOS.
///
/// Driven strictly by AppKit's live-resize state (`!hidden && in_live_resize`): an ordinary
/// redraw (`resizing == false`) firing mid-drag preserves live-resize transaction ownership until
/// `NSWindowDidEndLiveResizeNotification`, while non-live synchronous redraws (zoom / scale
/// change, where `in_live_resize == false`) never arm `PresentFlag::live`.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn macos_live_resize_transaction(
    hidden: bool,
    in_live_resize: bool,
) -> bool {
    !hidden && in_live_resize
}

/// RAII re-entrancy guard for [`Host::draw_with`], ensuring nested or unwinding draws never
/// corrupt frame-stage state or double-acquire a drawable.
#[doc(hidden)] pub struct DrawGuard<'a> {
    #[doc(hidden)] pub host: &'a mut Host,
}

impl<'a> DrawGuard<'a> {
    #[doc(hidden)] pub fn enter(host: &'a mut Host) -> Option<Self> {
        if host.in_draw {
            return None;
        }
        host.in_draw = true;
        Some(Self { host })
    }
}

impl Drop for DrawGuard<'_> {
    fn drop(&mut self) {
        self.host.in_draw = false;
    }
}

impl FrameHost for WindowFrame<'_> {
    type Drawable = rune_gpu::SurfaceTexture;
    type Prepared = PreparedWindowFrame;

    fn gate(&mut self) -> Gate {
        if self.host.poll_gpu_loss() {
            return Gate::Skip;
        }
        let launcher = self.host.launcher();
        let Some(l) = self.host.win.as_ref() else {
            return Gate::Skip;
        };
        let hidden = launcher && !self.host.life.shown();
        let covered = (!launcher && !self.host.life.uncovered()) || l.minimized();
        #[cfg(target_os = "windows")]
        let owed = covered && !l.minimized() && l.covered_draw.drawing();
        #[cfg(not(target_os = "windows"))]
        let owed = false;
        if covered && !owed {
            // A covered window's clips stop presenting on their layers, as they stop being pulled.
            #[cfg(all(target_os = "windows", feature = "media"))]
            if let Some(w) = self.host.win.as_mut() {
                let native = &mut w.native;
                native.video_layers.release(native.mode.handover());
            }
            self.state.frame_scope.end();
            self.host.covered_frame();
            return Gate::Skip;
        }
        // A covered window's owed frame shows the settled state, as its first one uncovered does.
        if owed {
            self.host.app.rt_mut().settle_reveal();
        }
        // A missed frame's retry, or the timer pacing unpaced motion: input waits for it, and
        // `new_events` runs due timers meanwhile.
        let gate_now = crate::time::now();
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        {
            self.state.gate_now = Some(gate_now);
        }
        if !self.resizing && l.backing_off(gate_now) {
            return Gate::Skip;
        }
        // A device that died (a driver reset, a GPU removed, a resume from Modern Standby) and a
        // surface that refused its configuration can draw nothing: the window makes both again
        // before this frame, or waits out a retry of its own (`SurfaceRetries`) and then gives
        // them up. Neither can give a drawable, and wgpu panics asking one for it.
        if !self.host.replace_lost_surface() {
            return Gate::Skip;
        }
        // The radius a client-side frame rounds this window's bottom corners to, in device
        // pixels: zero unless it draws one, now and with a surface that composites alpha
        // (`corners`). Asked every frame, so a maximize or a tile that arrives with a configure
        // squares the next one.
        self.state.corners = self
            .host
            .win
            .as_ref()
            .map_or(0., |l| self.host.corner_radius(l));
        // A clip's layer began or stopped showing: the UI's swap chain composites premultiplied
        // only while one does (`video_layer`), made again before this frame draws.
        #[cfg(all(target_os = "windows", feature = "media"))]
        if let Some(premultiplied) = self
            .host
            .win
            .as_mut()
            .and_then(|w| w.native.video_layers.take_alpha())
            && let Err(error) = self.host.rebind_alpha(premultiplied)
        {
            if let Some(w) = self.host.win.as_mut() {
                w.native.video_layers.alpha_failed(premultiplied);
            }
            let msg = format!("the window's swap chain couldn't change its alpha for a clip's layer: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                Some(self.host.native_handle.key()),
                &msg,
            );
        }
        // Restore `Opaque` swap-chain alpha once `El::native_view_under`'s 2 s cooldown elapses.
        #[cfg(target_os = "windows")]
        {
            let vendor = self.host.gpu.as_ref().map_or(0, |(g, _)| g.vendor());
            let transparent = self.host.options.transparent;
            let restore_opaque = self.host.win.as_mut().is_some_and(|w| {
                let inputs = crate::window::win32::alpha::UnderAlphaInputs {
                    has_under: false,
                    has_handover: w.native.mode.handover().is_some(),
                    rebinding: matches!(
                        w.native.mode,
                        crate::window::win32::handover::SurfaceMode::Rebinding { .. }
                    ),
                    is_premultiplied: w.config.alpha_mode == rune_gpu::CompositeAlphaMode::PreMultiplied,
                    fixed_premultiplied: crate::window::win32::handover::hold_premultiplied(
                        transparent,
                        vendor,
                        w.config.alpha_mode,
                    ),
                    #[cfg(feature = "media")]
                    external_premultiplied: w.native.video_layers.wants_premultiplied(),
                    #[cfg(not(feature = "media"))]
                    external_premultiplied: false,
                    now: gate_now,
                };
                w.native.under_alpha.poll_opaque_restore(inputs)
            });
            if restore_opaque {
                if let Err(error) = self.host.rebind_alpha(false) {
                    if let Some(w) = self.host.win.as_mut() {
                        w.native.under_alpha.on_rebind_failed(false);
                    }
                    eprintln!("rune: couldn't restore opaque swap-chain alpha after native_view_under: {error}");
                }
                #[cfg(feature = "media")]
                if let Some(w) = self.host.win.as_mut() {
                    let vendor = self.host.gpu.as_ref().map_or(0, |(g, _)| g.vendor());
                    let base = crate::window::win32::handover::hold_premultiplied(
                        self.host.options.transparent,
                        vendor,
                        w.config.alpha_mode,
                    );
                    w.native
                        .video_layers
                        .hold_premultiplied(base || w.native.under_alpha.is_holding_premultiplied());
                }
            }
        }
        // Win11 compositor-clock pacing gates 1 present per vblank tick BEFORE checking `slot`
        // so skipped duplicate/mixed-refresh wakes never touch the swap-chain semaphore, while
        // `slot` (`FRAME_LATENCY = 2`) stays active alongside it to bound GPU queue depth.
        #[cfg(target_os = "windows")]
        let win32_urgent_admitted = {
            let urgent_req = !hidden && self.host.app.rt_mut().take_urgent_frame();
            if let Some(l) = self.host.win.as_mut() {
                if urgent_req {
                    l.admit_urgent_frame();
                }
                let comp_gate = l.gate_compositor_pace(
                    hidden || owed,
                    self.resizing,
                    self.from_display_tick,
                    gate_now,
                );
                if comp_gate
                    == crate::window::win32::compositor_pace::CompositorGateOutcome::Wait
                {
                    return Gate::Skip;
                }
                if !hidden
                    && let Some(surface) = l.surface.as_ref()
                    && l.native.slot.take_surface(surface) == slot::Take::Later
                {
                    l.native.compositor_pace.unclaim_frame();
                    l.note_settle_pace_compositor_wait(gate_now);
                    return Gate::Skip;
                }
                matches!(
                    comp_gate,
                    crate::window::win32::compositor_pace::CompositorGateOutcome::Admitted {
                        urgent: true
                    }
                )
            } else {
                false
            }
        };
        let Some(l) = self.host.win.as_mut() else {
            return Gate::Skip;
        };
        #[cfg(target_os = "windows")]
        if owed {
            l.covered_draw = l.covered_draw.step(CoveredDrawEvent::Drawn);
        }
        // The frame a due timer asked for is here, drawing or running covered below.
        l.timer_frame.drawn();
        // Starting the display link for a window that isn't on screen would wait for a tick that
        // sleeping displays never send, and a running link holds back its timers (`wake_deadline`).
        #[cfg(target_os = "macos")]
        if !hidden {
            if !l.natively_occluded() {
                l.native.prime.stop();
            } else if !l.native.prime.presumes_at(gate_now) {
                self.host.meter.skipped();
                self.state.frame_scope.end();
                self.host.missed_frame(Missed::Occluded, false);
                return Gate::Skip;
            }
        }
        #[cfg(not(target_os = "windows"))]
        if self.host.app.rt_mut().take_urgent_frame() && !hidden {
            l.admit_urgent_frame();
        }
        #[cfg(target_os = "macos")]
        if hidden {
            self.state.prewarm = l.native.panel.as_ref().map(|p| p.prewarm());
        }
        // Only a timer woke the resting window, so its frame may draw what's on screen. It
        // decides that before starting the display link, which would draw it at once anyway.
        #[cfg(target_os = "macos")]
        let deferred = l.timer_frame.quiet()
            && !hidden
            && !self.resizing
            && !l.native.prime.presumes_at(gate_now)
            && l.native
                .pacing
                .as_ref()
                .is_some_and(|p| p.defers_start(crate::time::now()));
        #[cfg(not(target_os = "macos"))]
        let deferred = false;
        #[cfg(target_os = "macos")]
        let slot_retry = l.native.slot_wake.take_active_retry();
        #[cfg(target_os = "macos")]
        let (target, urgent_admitted) = if hidden || deferred {
            (None, false)
        } else if self.resizing {
            if let Some(pacing) = &mut l.native.pacing {
                pacing.consume_urgent();
            }
            (None, false)
        } else if l.native.pacing.is_some() {
            if l.native.prime.presumes_at(gate_now) && !l.paced() {
                if let Some(pacing) = &mut l.native.pacing {
                    pacing.consume_urgent();
                }
                (None, false)
            } else {
                let opp = {
                    let _dl = StageGuard::enter(FrameStage::DisplayLink);
                    crate::platform::display_link::DisplayLink::next_frame_slot_with_retry(
                        &mut l.native.pacing,
                        &l.window,
                        slot_retry.map(|r| (r.target, r.urgent)),
                        |p| {
                            if let Some(log) = l.native.present_log.as_ref() {
                                log.poll_pacing(|seq, at| p.note_presented(seq, at));
                            }
                        },
                    )
                };
                let obs_on = self.host.frame_reports.obs_fast_path_target().is_some();
                if let Some(pacing) = l.native.pacing.as_mut() {
                    if obs_on {
                        pacing.drain_gate_skips(|code| {
                            self.host.frame_reports.deliver_gate_skip(code);
                        });
                    } else {
                        pacing.drain_gate_skips(|_| {});
                    }
                }
                let Some(target) = opp.target() else {
                    if obs_on
                        && let Some(log) = l.native.present_log.as_ref()
                    {
                        log.drain_obs_presented(|pt| {
                            self.host.frame_reports.deliver_presented_time(pt);
                        });
                    }
                    return Gate::Skip;
                };
                (target, opp.urgent_admitted())
            }
        } else {
            (None, false)
        };
        #[cfg(target_os = "windows")]
        let urgent_admitted = win32_urgent_admitted;
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let urgent_admitted = false;
        #[cfg(target_os = "macos")]
        let shown = if !hidden && l.native.prime.presumes_at(gate_now) {
            // A frame drawn while AppKit still launches the app isn't counted: AppKit says
            // nothing of the window until its own launch work is done, and the frames right
            // after it presume as those of a window made after the launch do.
            if !crate::platform::macos::launching() {
                l.native.prime.spend();
            }
            if let Some(surface) = l.surface.as_ref()
                && let Some(shown) = crate::platform::macos::PresumeShown::new(surface)
            {
                Some(shown)
            } else {
                self.host.meter.skipped();
                self.state.frame_scope.end();
                self.host.missed_frame(Missed::Occluded, false);
                return Gate::Skip;
            }
        } else {
            None
        };
        if self
            .host
            .native_handle
            .native
            .number
            .load(Ordering::Relaxed)
            == 0
        {
            self.host.native_handle.native.number.store(
                native_window_number(&l.window).unwrap_or(0),
                Ordering::Release,
            );
        }
        #[cfg(not(target_os = "macos"))]
        let target: Option<Instant> = None;
        if !hidden {
            self.host.meter.redraw(l.paced_for_stats() || deferred);
        }
        #[cfg(target_os = "macos")]
        let live_resize =
            !hidden && (self.resizing || crate::platform::macos::in_live_resize(&l.window));
        #[cfg(not(target_os = "macos"))]
        let live_resize = self.resizing;
        self.state.hidden = hidden;
        self.state.live_resize = live_resize;
        self.state.target = target;
        self.state.urgent_admitted = urgent_admitted;
        #[cfg(target_os = "macos")]
        {
            self.state.deferred = deferred;
            self.state.shown = shown;
        }
        if self.host.gpu.is_none() {
            return Gate::Skip;
        }
        self.state.profile.mark_entry();
        let tracing = self.host.is_tracing();
        let (Some(l), Some((_, renderer))) = (self.host.win.as_mut(), self.host.gpu.as_ref())
        else {
            return Gate::Skip;
        };
        // Only the window's loops asked for this frame (`LoopFrame`): a step of them may stand
        // for the whole of it (`Runtime::loop_step`), drawn only where they draw (`arm_loop`).
        let touch = l.loop_frame.take_touch();
        let untouched = touch == crate::window::surface::TouchKind::Untouched;
        if !untouched {
            self.state
                .profile
                .set_loop_why("something reached the window");
        }
        // The app's waker ran and its event is still on its way: what it brought may be readable now.
        let app_wake_pending = self.host.app_woken.is_pending();
        if untouched && app_wake_pending {
            self.state
                .profile
                .set_loop_why_if_none("an app wake on its way");
        }
        #[cfg(target_os = "macos")]
        let native_blocking = macos_native_blocking(
            self.state.shown.is_some(),
            l.native.materials.requires_sync()
                || l.native.native_views.requires_sync()
                || l.native.dot_cycles.requires_sync(),
        );
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let native_blocking = l.native.materials.native();
        #[cfg(not(any(
            target_os = "macos",
            all(target_os = "windows", feature = "windows-system-material")
        )))]
        let native_blocking = false;
        let window_frame_pending =
            super::super::opacity::motion_pending(self.host.app.rt(), &self.host.opacity);
        let frame_moving =
            super::super::opacity::motion_moving(&self.host.frame_move, &self.host.opacity);
        let loop_gate = crate::window::surface::LoopGate {
            untouched,
            app_wake_pending,
            hidden,
            live_resize,
            tracing,
            window_frame_pending,
            frame_moving,
            compositor_animating: self.host.app.compositor_animating(),
            native_blocking,
        };
        let srgb_matches = renderer.srgb_blend() == self.host.app.rt().srgb_blend()
            && !(self.host.wide_color_depth != self.host.app.rt().wide_color_depth()
                && crate::window::is_wide_color_config(&l.config));
        let compositor_draws_own = self.host.app.compositor_draws_own();
        let virtual_clock = self.host.virtual_clock_enabled();
        if self.try_skip_idle_armed_pose_tick(loop_gate, urgent_admitted, compositor_draws_own, srgb_matches, virtual_clock) {
            return Gate::Skip;
        }
        let resolved = super::quiet::resolve_pose_frame_decision(
            self.host.app.as_mut(),
            &self.host.app_woken,
            loop_gate,
            touch,
            compositor_draws_own,
            srgb_matches,
            virtual_clock,
        );
        if resolved.pre_polled {
            self.host.clipboard.flush_core(self.host.app.rt_mut());
        }
        let app_wake_pending = resolved.app_wake_pending;
        self.state.frame_decision = resolved.decision;
        if resolved.has_active_retained
            && self.state.frame_decision != crate::window::surface::FrameDecision::PoseOnly
        {
            let wheel_only = resolved.pose_touch == crate::window::surface::TouchKind::WheelOnly;
            let other_input = resolved.pose_touch == crate::window::surface::TouchKind::Other;
            self.host.app.rt_mut().record_pose_gate_rejection(
                wheel_only,
                other_input,
                resolved.runtime_pose,
                loop_gate.live_resize || loop_gate.frame_moving,
                compositor_draws_own || !srgb_matches,
            );
        }
        let external_wake = !untouched
            || app_wake_pending
            || self.resizing
            || self.host.win.as_ref().is_some_and(|l| !l.timer_frame.is_idle());
        self.note_settle_pace_begin(external_wake);
        self.select_quiet_or_draw(tracing, untouched, app_wake_pending, native_blocking, window_frame_pending, frame_moving, urgent_admitted)
    }

    fn before_acquire(&mut self) {
        // The frame moves before the drawable is acquired, so it has the new size; never while
        // the user holds the window's edge in a live resize.
        if !self.state.hidden && !self.state.live_resize {
            self.host
                .step_frame(self.state.target.unwrap_or_else(crate::time::now));
        }
        #[cfg(target_os = "macos")]
        let tracing = self.host.is_tracing();
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            let in_live_resize = crate::platform::macos::in_live_resize(&l.window);
            l.set_live_resize(macos_live_resize_transaction(self.state.hidden, in_live_resize));
        }
        // Acquire before latching live values so a drawable wait cannot age the input.
        l.backoff_step(BackoffEvent::Lapsed);
        #[cfg(target_os = "macos")]
        {
            let nd = Self::wants_native_dot_cycles(self.state.hidden, self.host.app.rt(), tracing);
            let p = &mut self.host.app.rt_mut().paint;
            p.set_native_materials(l.native.materials.native());
            p.set_native_dot_cycles(nd);
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        {
            self.host
                .app
                .rt_mut()
                .paint
                .set_windows_acrylic_materials(l.native.materials.native());
        }
        #[cfg(target_os = "windows")]
        {
            let suppress = crate::window::win32::alpha::should_suppress_under_punch(
                l.native.mode.handover().is_some(),
                l.config.alpha_mode == rune_gpu::CompositeAlphaMode::PreMultiplied,
                l.native.under_alpha.is_refused(),
            );
            self.host.app.rt_mut().paint.set_suppress_under_punch(suppress);
        }
        if self.host.frame_reports.wanted() {
            self.host.frame_reports.set_refresh(display_hz(l));
        }
    }

    fn needs_reblend(&self) -> bool {
        let rt = self.host.app.rt();
        let srgb = self.host.gpu.as_ref().is_some_and(|(_, renderer)| renderer.srgb_blend() != rt.srgb_blend());
        let depth = self.host.wide_color_depth != rt.wide_color_depth()
            && self.host.win.as_ref().is_some_and(|l| crate::window::is_wide_color_config(&l.config));
        srgb || depth
    }

    fn reblend(&mut self) -> bool {
        self.reblend_surface()
    }

    fn step_quiet(&mut self) -> StepInfo { self.run_step_quiet() }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool { self.check_unchanged(info) }

    fn on_unchanged(&mut self, info: &StepInfo) { self.handle_unchanged(info); }

    fn on_quiet_will_draw(&mut self) { self.prepare_quiet_draw(); }

    fn acquire(&mut self) -> Acquire<rune_gpu::SurfaceTexture> {
        if self.host.poll_gpu_loss() {
            return Acquire::Missed(Missed::Unconfigured);
        }
        self.state.profile.mark_start();
        if let Err(missed) = self.prepare_surface_for_acquire() {
            return Acquire::Missed(missed);
        }
        #[cfg(target_os = "macos")]
        if !self.prepare_macos_acquire() {
            return Acquire::Missed(Missed::Unconfigured);
        }
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        let Some(surface) = l.surface.as_ref() else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        let configures_before = self.host.meter.totals().configures;
        let frame = {
            let _acquire = StageGuard::enter(FrameStage::Acquire);
            #[cfg(target_os = "macos")]
            let acquired = acquire_with_cause(
                surface,
                gpu,
                &l.config,
                l.surface_ok,
                1,
                &mut self.host.meter,
                &mut self.state.timeout_cause,
            );
            #[cfg(not(target_os = "macos"))]
            let acquired = acquire(
                surface,
                gpu,
                &l.config,
                l.surface_ok,
                1,
                &mut self.host.meter,
            );
            if self.host.meter.totals().configures != configures_before {
                l.bump_swap_generation();
            }
            match acquired {
                Ok(frame) => {
                    #[cfg(target_os = "macos")]
                    l.native.slot_wake.note_acquired();
                    self.host.terminal_loss.note_frame_texture_acquired_direct();
                    frame
                }
                Err(missed) => return Acquire::Missed(missed),
            }
        };
        self.state.profile.mark_acquired();
        quiet_app::note_post_acquire_ready(&mut self.state.post_acquire_live_checked);
        if !self.state.post_acquire_done {
            self.state.post_acquire_done = true;
            // A covered window's owed frame (`CoveredDraw`) draws settled and stays covered: live, its
            // loops would ask for frames no one sees.
            if !self.state.hidden
                && !self.host.life.covered()
                && !self.host.app.rt().live_visible()
                && {
                    let size = l.window.inner_size();
                    size.width > 0 && size.height > 0
                }
            {
                // Uncovered after a missed frame said it was occluded.
                self.host.app.set_live_visible(true);
                self.host.app.rt_mut().settle_reveal();
                #[cfg(target_os = "macos")]
                if l.native.pacing.is_none() && !self.host.pacing_waits {
                    l.native.pacing = crate::platform::display_link::DisplayLink::new(
                        &l.window,
                        self.host.frame_wake.clone(),
                    )
                    .map(|p| self.host.pacing_config.apply(p));
                }
            }
            let now = *self.state.now.get_or_insert_with(crate::time::now);
            self.host.open_trace_if_needed(now);
            // `--window-script` times its events from this, the window's first drawn frame.
            self.host.start_window_script(now);
        }
        #[cfg(target_os = "macos")]
        if let Some(l) = self.host.win.as_ref() {
            self.state.drawable = l
                .native
                .present
                .as_ref()
                .and(l.native.present_log.as_ref())
                .and_then(|log| log.acquired());
            self.state.transactional = l.native.materials.presents_with_transaction();
        }
        Acquire::Ready(frame)
    }

    fn step_runtime(&mut self) -> StepInfo {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.host.frame_reports.latch_input();
        let now = *self.state.now.get_or_insert_with(crate::time::now);
        let frame_time = self.state.target.unwrap_or(now);
        #[cfg(target_os = "macos")]
        {
            self.state.frame_time = Some(frame_time);
        }
        let resting = !self.state.live_resize && !self.host.window_motion_moving() && !self.host.window_motion_pending();
        self.host.app.rt_mut().host.window_resting = resting;
        crate::marks::mark_once(&FIRST_BUILD, "frame.first.build");
        if self.state.hidden
            && self
                .host
                .win
                .as_ref()
                .is_some_and(|l| l.first_frame.settles())
        {
            self.host.app.rt_mut().settle_reveal();
        }
        let edr_changed = self.host.flush_edr_for_frame();
        let shaders_changed = self.host.flush_element_shader_statuses();
        if edr_changed || shaders_changed {
            self.state.frame_decision = crate::window::surface::FrameDecision::Full;
        }
        let virtual_clock = self.host.virtual_clock_enabled();
        let mut loop_patched = take_loop_patched_scratch();
        let stepped = if self.state.frame_decision
            == crate::window::surface::FrameDecision::LoopOnly
            && !virtual_clock
        {
            loop_step_into(
                &mut self.host.clock,
                self.host.app.rt_mut(),
                frame_time,
                &mut loop_patched,
            )
        } else {
            Err("")
        };
        if let Err(why) = stepped
            && !why.is_empty()
        {
            self.state.profile.set_loop_why(why);
        }
        let pose_stepped = if self.state.frame_decision
            == crate::window::surface::FrameDecision::PoseOnly
            && !self.state.hidden
            && !virtual_clock
        {
            let _motion = StageGuard::enter(FrameStage::Motion);
            match self.host.try_step_retained_pose_only() {
                Ok(plan) => Some(plan),
                Err(_) => {
                    self.state.frame_decision = crate::window::surface::FrameDecision::Full;
                    None
                }
            }
        } else {
            None
        };
        let (animating, dt) = if self.state.hidden {
            recycle_loop_patched_scratch(loop_patched);
            self.host.clock.hold(frame_time);
            (self.host.app.frame(0.0), 0.0)
        } else if let Some(vdt) = self.host.take_virtual_dt() {
            recycle_loop_patched_scratch(loop_patched);
            self.host.clock.hold(frame_time);
            (
                self.host.app.frame(vdt) && self.host.has_pending_virtual_dt(),
                vdt,
            )
        } else if let Some(plan) = pose_stepped {
            recycle_loop_patched_scratch(loop_patched);
            self.host.clock.hold(frame_time);
            self.state.pose_plan = Some(plan);
            self.state.encoded_present_frame_id = Some(plan.encoded_frame_id);
            (self.host.app.rt().retained_present_animating(), 0.0)
        } else if let Ok(dt) = stepped {
            self.state.ran_loop_step = true;
            if !loop_patched.is_empty() {
                if let Some(prev) = self.state.looped.replace(loop_patched) {
                    recycle_loop_patched_scratch(prev);
                }
            } else {
                recycle_loop_patched_scratch(loop_patched);
            }
            (self.host.app.rt().animating, dt)
        } else {
            recycle_loop_patched_scratch(loop_patched);
            let compositing = self.host.app.compositor_animating();
            self.host
                .app
                .clock_advance(&mut self.host.clock, frame_time, compositing)
        };
        // `RUNE_LOOP_CHECK=1`: how the loop-only step this frame stood in for compares with it.
        self.state.profile.take_loop_check(self.host.app.rt_mut());
        let _ = self.host.app.rt_mut().take_urgent_frame();
        let _ = self.host.app.rt_mut().take_hold_frame();
        self.host.ensure_edr_observer();
        let _ = self.host.poll_gpu_loss();
        StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms: 0.0,
            presents_at: self.state.target,
        }
    }

    fn post_step_check(&mut self, info: &mut StepInfo) -> PostStepCheck {
        self.post_step_check_inner(info)
    }

    fn prepare_reacquire(&mut self, reason: ReacquireReason, info: &mut StepInfo) -> bool {
        self.prepare_reacquire_inner(reason, info)
    }

    fn on_drawable_dropped(&mut self) {
        self.on_drawable_dropped_inner();
    }

    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        self.on_missed_inner(missed, stepped);
    }

    fn sync_after_step(&mut self, info: &mut StepInfo) {
        self.sync_after_step_inner(info);
    }

    fn prepare_render(
        &mut self,
        drawable: rune_gpu::SurfaceTexture,
        info: &mut StepInfo,
    ) -> RenderPrep<PreparedWindowFrame> {
        #[cfg(target_os = "windows")]
        {
            let prep = self.prepare_render_inner(drawable, info);
            if matches!(prep, RenderPrep::Abort) {
                self.state.frame_scope.end();
                self.flush_deferred_win32_ime();
            }
            prep
        }
        #[cfg(not(target_os = "windows"))]
        self.prepare_render_inner(drawable, info)
    }

    fn render(&mut self, prepared: &mut PreparedWindowFrame, info: &StepInfo) -> bool {
        self.render_inner(prepared, info)
    }

    fn submit_and_present(&mut self, prepared: PreparedWindowFrame, info: &StepInfo) -> Instant {
        self.submit_and_present_inner(prepared, info)
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.host.clock), self.host.app.rt_mut())
    }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        self.settle_window_frame(submitted, info);
        if let Some(buf) = self.state.looped.take() {
            recycle_loop_patched_scratch(buf);
        }
        #[cfg(target_os = "windows")]
        self.flush_deferred_win32_ime();
    }
}
