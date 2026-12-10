use super::*;

impl FrameHost for WindowFrame<'_> {
    type Drawable = wgpu::SurfaceTexture;
    type Prepared = PreparedWindowFrame;

    fn gate(&mut self) -> Gate {
        if self.host.poll_gpu_loss() { return Gate::Skip; }
        let launcher = self.host.launcher();
        let Some(l) = self.host.win.as_ref() else { return Gate::Skip };
        let hidden = launcher && !self.host.life.shown();
        let covered = (!launcher && !self.host.life.uncovered()) || l.minimized();
        #[cfg(target_os = "windows")]
        let owed = covered && !l.minimized() && l.covered_draw.drawing();
        #[cfg(not(target_os = "windows"))]
        let owed = false;
        if covered && !owed {
            // A covered window's clips stop presenting on their layers, as they stop being pulled.
            #[cfg(target_os = "windows")]
            if let Some(w) = self.host.win.as_mut() {
                let native = &mut w.native;
                native.video_layers.release(native.mode.handover());
            }
            self.state.frame_scope.end();
            self.host.covered_frame();
            return Gate::Skip;
        }
        // A covered window's owed frame shows the settled state, as its first one uncovered does.
        if owed { self.host.app.rt_mut().settle_reveal(); }
        // A missed frame's retry, or the timer pacing unpaced motion: input waits for it, and
        // `new_events` runs due timers meanwhile.
        if !self.resizing && l.backing_off(crate::time::now()) { return Gate::Skip; }
        // A device that died (a driver reset, a GPU removed, a resume from Modern Standby) and a
        // surface that refused its configuration can draw nothing: the window makes both again
        // before this frame, or waits out a retry of its own (`SurfaceRetries`) and then gives
        // them up. Neither can give a drawable, and wgpu panics asking one for it.
        if !self.host.replace_lost_surface() { return Gate::Skip; }
        // The radius a client-side frame rounds this window's bottom corners to, in device
        // pixels: zero unless it draws one, now and with a surface that composites alpha
        // (`corners`). Asked every frame, so a maximize or a tile that arrives with a configure
        // squares the next one.
        self.state.corners = self.host.win.as_ref().map_or(0., |l| self.host.corner_radius(l));
        // A clip's layer began or stopped showing: the UI's swap chain composites premultiplied
        // only while one does (`video_layer`), made again before this frame draws.
        #[cfg(target_os = "windows")]
        if let Some(premultiplied) = self.host.win.as_mut().and_then(|w| w.native.video_layers.take_alpha())
            && let Err(error) = self.host.rebind_alpha(premultiplied)
        {
            if let Some(w) = self.host.win.as_mut() {
                w.native.video_layers.alpha_failed(premultiplied);
            }
            eprintln!("rune: the window's swap chain couldn't change its alpha for a clip's layer: {error}");
        }
        // The swap chain still holds a frame the compositor hasn't shown: this one draws when it
        // has room, built from the input that came by then (`slot`).
        #[cfg(target_os = "windows")]
        if !hidden && let Some(l) = self.host.win.as_mut() && let Some(surface) = l.surface.as_ref() {
            let handle = self.host.native_handle.clone();
            if l.native.slot.take_surface(surface, move || handle.send(|slot| WakeEvent::FrameSlot(slot, 0))) == slot::Take::Later { return Gate::Skip; }
        }
        let Some(l) = self.host.win.as_mut() else { return Gate::Skip };
        #[cfg(target_os = "windows")]
        if owed { l.covered_draw = l.covered_draw.step(CoveredDrawEvent::Drawn); }
        // The frame a due timer asked for is here, drawing or running covered below.
        l.timer_frame.drawn();
        // Starting the display link for a window that isn't on screen would wait for a tick that
        // sleeping displays never send, and a running link holds back its timers (`wake_deadline`).
        #[cfg(target_os = "macos")]
        if !hidden {
            if !l.natively_occluded() {
                l.native.prime.stop();
            } else if !l.native.prime.presumes() {
                self.host.meter.skipped();
                self.state.frame_scope.end();
                self.host.missed_frame(Missed::Occluded, false);
                return Gate::Skip;
            }
        }
        if self.host.app.rt_mut().take_urgent_frame() && !hidden {
            l.admit_urgent_frame();
        }
        #[cfg(target_os = "macos")]
        if hidden { self.state.prewarm = l.native.panel.as_ref().map(|p| p.prewarm()); }
        // Only a timer woke the resting window, so its frame may draw what's on screen. It
        // decides that before starting the display link, which would draw it at once anyway.
        #[cfg(target_os = "macos")]
        let deferred = l.timer_frame.quiet() && !hidden && !self.resizing && !l.native.prime.presumes()
            && l.native.pacing.as_ref().is_some_and(|p| p.defers_start(crate::time::now()));
        #[cfg(not(target_os = "macos"))]
        let deferred = false;
        #[cfg(target_os = "macos")]
        let slot_retry = l.native.slot_wake.take_active_retry();
        #[cfg(target_os = "macos")]
        let (target, urgent_admitted) = if hidden || deferred {
            (None, false)
        } else if self.resizing {
            if let Some(pacing) = &mut l.native.pacing { pacing.consume_urgent(); }
            (None, false)
        } else if l.native.pacing.is_some() {
            if l.native.prime.presumes() && l.native.pacing.as_ref().is_some_and(|p| !p.paced()) {
                if let Some(pacing) = &mut l.native.pacing { pacing.consume_urgent(); }
                (None, false)
            } else {
                let opp = {
                    let _dl = StageGuard::enter(FrameStage::DisplayLink);
                    crate::platform::display_link::DisplayLink::next_frame_slot_with_retry(
                        &mut l.native.pacing,
                        &l.window,
                        slot_retry.map(|r| (r.target, r.urgent)),
                        |p| {
                            if let Some(log) = l.native.present_log.as_ref() { log.poll_pacing(|seq, at| p.note_presented(seq, at)); }
                        },
                    )
                };
                let Some(target) = opp.target() else { return Gate::Skip };
                (target, opp.urgent_admitted())
            }
        } else {
            (None, false)
        };
        #[cfg(not(target_os = "macos"))]
        let urgent_admitted = false;
        #[cfg(target_os = "macos")]
        let shown = if !hidden && l.native.prime.presumes() {
            // A frame drawn while AppKit still launches the app isn't counted: AppKit says
            // nothing of the window until its own launch work is done, and the frames right
            // after it presume as those of a window made after the launch do.
            if !crate::platform::macos::launching() { l.native.prime.spend(); }
            if let Some(surface) = l.surface.as_ref()
                && let Some(shown) = crate::platform::macos::PresumeShown::new(surface) {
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
        if self.host.native_handle.native.number.load(Ordering::Relaxed) == 0 {
            self.host.native_handle.native.number.store(native_window_number(&l.window).unwrap_or(0), Ordering::Release);
        }
        #[cfg(not(target_os = "macos"))]
        let target: Option<Instant> = None;
        if !hidden { self.host.meter.redraw(l.paced_for_stats() || deferred); }
        #[cfg(target_os = "macos")]
        let live_resize = !hidden && (self.resizing || crate::platform::macos::in_live_resize(&l.window));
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
        if self.host.gpu.is_none() { return Gate::Skip; }
        self.state.profile.mark_entry();
        let tracing = self.host.is_tracing();
        let (Some(l), Some((_, renderer))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else { return Gate::Skip };
        // Only the window's loops asked for this frame (`LoopFrame`): a step of them may stand
        // for the whole of it (`Runtime::loop_step`), drawn only where they draw (`arm_loop`).
        let touch = l.loop_frame.take_touch();
        let untouched = touch == crate::window::surface::TouchKind::Untouched;
        if !untouched { self.state.profile.set_loop_why("something reached the window"); }
        // The app's waker ran and its event is still on its way: what it brought may be readable now.
        let app_wake_pending = self.host.app_woken.is_pending();
        if untouched && app_wake_pending { self.state.profile.set_loop_why_if_none("an app wake on its way"); }
        #[cfg(target_os = "macos")]
        let native_blocking = macos_native_blocking(self.state.shown.is_some(), l.native.materials.requires_sync() || l.native.native_views.requires_sync() || l.native.dot_cycles.requires_sync());
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let native_blocking = l.native.materials.native();
        #[cfg(not(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material"))))]
        let native_blocking = false;
        let window_frame_pending = super::super::opacity::motion_pending(self.host.app.rt(), &self.host.opacity);
        let frame_moving = super::super::opacity::motion_moving(&self.host.frame_move, &self.host.opacity);
        let loop_gate = crate::window::surface::LoopGate {
            untouched, app_wake_pending, hidden, live_resize,
            tracing,
            window_frame_pending, frame_moving,
            compositor_animating: self.host.app.compositor_animating(),
            native_blocking,
        };
        let has_active_retained = self.host.app.rt().has_active_retained_layers();
        let has_busy_retained = self.host.app.rt().has_busy_retained_layers();
        let runtime_pose = if has_active_retained { self.host.app.rt().can_pose_only_frame() } else { Err(crate::present::PoseRejectReason::NoArmedLayer) };
        let srgb_matches = renderer.srgb_blend() == self.host.app.rt().srgb_blend();
        let compositor_draws_own = self.host.app.compositor_draws_own();
        self.state.frame_decision = crate::window::surface::decide_frame_path(
            loop_gate,
            crate::window::surface::PoseGate {
                touch,
                has_active_retained,
                has_busy_retained,
                runtime_allows_pose: runtime_pose.is_ok(),
                compositor_draws_own,
                srgb_matches,
            },
        );
        if has_active_retained && self.state.frame_decision != crate::window::surface::FrameDecision::PoseOnly {
            let wheel_only = touch == crate::window::surface::TouchKind::WheelOnly;
            let other_input = touch == crate::window::surface::TouchKind::Other;
            self.host.app.rt_mut().record_pose_gate_rejection(wheel_only, other_input, runtime_pose, loop_gate.live_resize || loop_gate.frame_moving, compositor_draws_own || !srgb_matches);
        }
        // Only a timer or proven resting producer-only app invalidation woke the window: build
        // the frame first, and take no drawable when it draws what's on screen.
        let quiet_origin = l.timer_frame.take_quiet_origin();
        let quiet_base = quiet_origin.is_some() && !hidden && !live_resize && Presented::is_valid(&l.presented)
            && !self.host.app.compositor_animating()
            && !self.host.app.compositor_draws_own()
            && !tracing
            && self.host.app.rt().live_visible()
            && !window_frame_pending && !frame_moving
            && !self.host.app.rt().has_pending_frame_captures()
            && !self.host.app.rt().has_pending_subtree_captures()
            && !self.host.app.rt().has_pending_after_presented()
            && renderer.srgb_blend() == self.host.app.rt().srgb_blend();
        #[cfg(target_os = "macos")]
        let quiet_base = quiet_base && !native_blocking;
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let quiet_base = quiet_base && !l.native.materials.native();
        let quiet = quiet_base && match quiet_origin {
            Some(crate::window::surface::QuietOrigin::Timer) => true,
            Some(crate::window::surface::QuietOrigin::App) => {
                let swap = l.surface.as_ref().map_or(0, crate::window::surface::configure::generation);
                let surface = crate::window::surface::PresentedSurface { swap, has_alpha: l.alpha.is_some(), corners: self.state.corners };
                #[cfg(x11)]
                let resize_ok = !l.has_pending_surface_resize();
                #[cfg(not(x11))]
                let resize_ok = true;
                #[cfg(target_os = "windows")]
                let video_ok = !l.native.video_layers.needs_frame();
                #[cfg(not(target_os = "windows"))]
                let video_ok = true;
                l.surface_ok && swap != 0 && resize_ok && video_ok && !app_wake_pending && !urgent_admitted
                    && self.host.after_presented.is_empty() && self.host.subtree_readbacks.is_empty()
                    && l.presented.as_ref().is_some_and(|p| p.matches_surface(surface))
                    && crate::window::surface::resting_app_runtime_eligible(self.host.app.rt())
            }
            None => false,
        };
        if quiet {
            self.state.quiet_origin = quiet_origin;
            #[cfg(target_os = "macos")]
            l.set_live_resize(false);
            l.backoff_step(BackoffEvent::Lapsed);
            #[cfg(target_os = "macos")]
            { let nd = Self::wants_native_dot_cycles(self.state.hidden, self.host.app.rt(), tracing); let p = &mut self.host.app.rt_mut().paint; p.set_native_materials(l.native.materials.native()); p.set_native_dot_cycles(nd); }
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            { self.host.app.rt_mut().paint.set_windows_acrylic_materials(l.native.materials.native()); }
            if self.state.frame_decision == crate::window::surface::FrameDecision::PoseOnly {
                self.state.frame_decision = crate::window::surface::FrameDecision::Full;
            }
            if self.host.frame_reports.wanted() { self.host.frame_reports.set_refresh(display_hz(l)); }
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

    fn before_acquire(&mut self) {
        // The frame moves before the drawable is acquired, so it has the new size; never while
        // the user holds the window's edge in a live resize.
        if !self.state.hidden && !self.state.live_resize {
            self.host.step_frame(self.state.target.unwrap_or_else(crate::time::now));
        }
        #[cfg(target_os = "macos")]
        let tracing = self.host.is_tracing();
        let Some(l) = self.host.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        l.set_live_resize(self.resizing && self.state.live_resize);
        // Acquire before latching live values so a drawable wait cannot age the input.
        l.backoff_step(BackoffEvent::Lapsed);
        #[cfg(target_os = "macos")]
        { let nd = Self::wants_native_dot_cycles(self.state.hidden, self.host.app.rt(), tracing); let p = &mut self.host.app.rt_mut().paint; p.set_native_materials(l.native.materials.native()); p.set_native_dot_cycles(nd); }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        { self.host.app.rt_mut().paint.set_windows_acrylic_materials(l.native.materials.native()); }
        if self.host.frame_reports.wanted() { self.host.frame_reports.set_refresh(display_hz(l)); }
    }

    fn needs_reblend(&self) -> bool {
        self.host.gpu.as_ref().is_some_and(|(_, renderer)| renderer.srgb_blend() != self.host.app.rt().srgb_blend())
    }

    fn reblend(&mut self) -> bool { self.reblend_surface() }

    fn step_quiet(&mut self) -> StepInfo {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.host.frame_reports.latch_input();
        let now = crate::time::now();
        self.state.now = Some(now);
        self.host.app.rt_mut().host.window_resting = true;
        let at = self.state.target.unwrap_or(now);
        #[cfg(target_os = "macos")]
        { self.state.frame_time = Some(at); }
        let (animating, dt) = crate::runtime::RuntimeCore::with_passive_shape_mode_in(
            self,
            |h| h.host.app.rt_mut(),
            crate::el::PassiveShapeMode::Hold,
            |h| {
                // Skip loop_step when a passive shape is dirty so clock_advance updates scene loop
                // poses before on_quiet_will_draw repaints in Live mode (avoids 1-frame stale pose).
                let use_loop = h.state.frame_decision == crate::window::surface::FrameDecision::LoopOnly && !h.host.app.rt().has_dirty_versioned_shape();
                let step = if use_loop { loop_step(&mut h.host.clock, h.host.app.rt_mut(), at) } else { Err("") };
                match step {
                    Ok((patched, dt)) => {
                        h.state.ran_loop_step = true;
                        if !patched.is_empty() { h.state.looped = Some(patched); }
                        (h.host.app.rt().animating, dt)
                    }
                    Err(why) => {
                        if !why.is_empty() { h.state.profile.set_loop_why(why); }
                        h.host.app.clock_advance(&mut h.host.clock, at, false)
                    }
                }
            },
        );
        self.state.profile.take_loop_check(self.host.app.rt_mut());
        let _ = self.host.poll_gpu_loss();
        self.state.quiet_step = Some(now.elapsed());
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: self.state.target }
    }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        let (Some(l), Some((_, renderer))) = (self.host.win.as_ref(), self.host.gpu.as_ref()) else { return false };
        if !l.surface_ok { return false; }
        let swap = l.surface.as_ref().map_or(0, crate::window::surface::configure::generation);
        if swap == 0 { return false; }
        #[cfg(x11)]
        if l.has_pending_surface_resize() { return false; }
        #[cfg(target_os = "windows")]
        if l.native.video_layers.needs_frame() { return false; }
        #[cfg(target_os = "macos")]
        if macos_native_blocking(self.state.shown.is_some(), l.native.materials.requires_sync() || l.native.native_views.requires_sync() || l.native.dot_cycles.requires_sync()) { return false; }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if l.native.materials.native() { return false; }
        let surface = crate::window::surface::PresentedSurface { swap, has_alpha: l.alpha.is_some(), corners: self.state.corners };
        let now = self.state.now.unwrap_or_else(crate::time::now);
        #[cfg(target_os = "macos")]
        let next_tick = if self.state.deferred { l.native.pacing.as_ref().map(|p| p.tick_after(now)) } else { l.next_tick(now) };
        #[cfg(not(target_os = "macos"))]
        let next_tick = l.next_tick(now);
        let origin = self.state.quiet_origin.unwrap_or(crate::window::surface::QuietOrigin::Timer);
        quiet_frame_unchanged_with(&*self.host.app, l.presented.as_ref(), &l.config, surface, renderer.srgb_blend(), self.state.looped.is_some(), info.animating, next_tick, origin)
    }

    fn on_unchanged(&mut self, _info: &StepInfo) {
        let menu_scheme = self.host.effective_menu_scheme();
        let Some(l) = self.host.win.as_mut() else { return };
        sync_platform_core(l, self.host.app.rt_mut(), &mut self.host.secure_input, &mut self.host.ime, self.host.ime_waits, &self.host.clipboard, menu_scheme);
        crate::haptics::flush_live(self.host.app.rt_mut(), !self.state.hidden);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.host.sync_wayland_drop();
        let Some(l) = self.host.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        l.redraw_step(RedrawEvent::DrewOutsidePaint);
        // When `deferred` is true, the link was already `Stopped` or `Coasting`: leave a coasting
        // countdown running without aborting or extending it.
        #[cfg(target_os = "macos")]
        if !self.state.deferred { l.stop_pacing(); }
        #[cfg(not(target_os = "macos"))]
        l.stop_pacing();
        self.host.meter.set_pacing(l.pacing_state(false));
        self.state.frame_scope.end();
        self.host.frame_reports.unchanged(self.state.target);
    }

    fn on_quiet_will_draw(&mut self) {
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

    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> {
        if self.host.poll_gpu_loss() { return Acquire::Missed(Missed::Unconfigured); }
        self.state.profile.mark_start();
        if let Err(missed) = self.prepare_surface_for_acquire() {
            return Acquire::Missed(missed);
        }
        #[cfg(target_os = "macos")]
        if !self.prepare_macos_acquire() { return Acquire::Missed(Missed::Unconfigured); }
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        let Some(surface) = l.surface.as_ref() else { return Acquire::Missed(Missed::Unconfigured) };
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
            let acquired = acquire(surface, gpu, &l.config, l.surface_ok, 1, &mut self.host.meter);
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
        if !self.state.post_acquire_done {
            self.state.post_acquire_done = true;
            // A covered window's owed frame (`CoveredDraw`) draws settled and stays covered: live, its
            // loops would ask for frames no one sees.
            if !self.state.hidden && !self.host.life.covered() && !self.host.app.rt().live_visible()
                && { let size = l.window.inner_size(); size.width > 0 && size.height > 0 }
            {
                // Uncovered after a missed frame said it was occluded.
                self.host.app.set_live_visible(true);
                self.host.app.rt_mut().settle_reveal();
                #[cfg(target_os = "macos")]
                if l.native.pacing.is_none() && !self.host.pacing_waits {
                    l.native.pacing = crate::platform::display_link::DisplayLink::new(&l.window, self.host.frame_wake.clone())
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
            self.state.drawable = l.native.present.as_ref().and(l.native.present_log.as_ref()).and_then(|log| log.acquired());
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
        { self.state.frame_time = Some(frame_time); }
        let resting = !self.host.window_motion_moving() && !self.host.window_motion_pending(); self.host.app.rt_mut().host.window_resting = resting;
        crate::marks::mark_once(&FIRST_BUILD, "frame.first.build");
        if self.state.hidden && self.host.win.as_ref().is_some_and(|l| l.first_frame.settles()) {
            self.host.app.rt_mut().settle_reveal();
        }
        if self.host.flush_edr_for_frame() { self.state.frame_decision = crate::window::surface::FrameDecision::Full; }
        let virtual_clock = self.host.virtual_clock_enabled();
        let stepped = if self.state.frame_decision == crate::window::surface::FrameDecision::LoopOnly && !virtual_clock {
            loop_step(&mut self.host.clock, self.host.app.rt_mut(), frame_time)
        } else {
            Err("")
        };
        if let Err(why) = stepped && !why.is_empty() { self.state.profile.set_loop_why(why); }
        let pose_stepped = if self.state.frame_decision == crate::window::surface::FrameDecision::PoseOnly && !self.state.hidden && !virtual_clock {
            match self.host.try_step_retained_pose_only() {
                Ok(plan) => Some(plan),
                Err(_) => { self.state.frame_decision = crate::window::surface::FrameDecision::Full; None }
            }
        } else {
            None
        };
        let (animating, dt) = if self.state.hidden {
            self.host.clock.hold(frame_time);
            (self.host.app.frame(0.0), 0.0)
        } else if let Some(vdt) = self.host.take_virtual_dt() {
            self.host.clock.hold(frame_time);
            (self.host.app.frame(vdt) && self.host.has_pending_virtual_dt(), vdt)
        } else if let Some(plan) = pose_stepped {
            self.host.clock.hold(frame_time);
            self.state.pose_plan = Some(plan);
            self.state.encoded_present_frame_id = Some(plan.encoded_frame_id);
            (self.host.app.rt().retained_present_animating(), 0.0)
        } else if let Ok((patched, dt)) = stepped {
            self.state.ran_loop_step = true;
            if !patched.is_empty() {
                self.state.looped = Some(patched);
            }
            (self.host.app.rt().animating, dt)
        } else {
            let compositing = self.host.app.compositor_animating();
            self.host.app.clock_advance(&mut self.host.clock, frame_time, compositing)
        };
        // `RUNE_LOOP_CHECK=1`: how the loop-only step this frame stood in for compares with it.
        self.state.profile.take_loop_check(self.host.app.rt_mut());
        let _ = self.host.app.rt_mut().take_urgent_frame();
        let _ = self.host.app.rt_mut().take_hold_frame();
        self.host.ensure_edr_observer();
        let _ = self.host.poll_gpu_loss();
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: self.state.target }
    }

    fn post_step_check(&mut self, info: &mut StepInfo) -> PostStepCheck {
        #[cfg(not(any(target_os = "macos", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        let _ = info;
        // frame-profile, `RUNE_MISS_LOOP_FRAMES=<n>`: every nth loop-only frame ends here as if its
        // drawable never came, after the step: what the next frame redraws (with
        // `RUNE_LOOP_CHECK=2`, whether its picture is right).
        #[cfg(feature = "frame-profile")]
        if !self.state.profile.forced_miss_checked {
            self.state.profile.forced_miss_checked = true;
            if self.state.looped.is_some() && crate::window::surface::loop_frame::forced_miss() {
                return PostStepCheck::Missed(Missed::Timeout);
            }
        }
        #[cfg(target_os = "macos")]
        if !self.state.materials_checked {
            self.state.materials_checked = true;
            self.ensure_dot_cycles_for_capture(info);
            let rt = self.host.app.rt();
            let (draws, scale) = crate::system_material::present_draws(rt);
            let (nv_draws, _) = crate::native_view::present_draws(rt);
            let dc_draws = rt.paint.host_dot_cycles();
            let transparent = rt.transparent;
            if let Some(l) = self.host.win.as_mut()
                && l.surface.as_ref().is_some_and(|surface| {
                    l.native.materials.update_draws(transparent, draws, scale, &l.window, surface)
                        | l.native.native_views.update_draws(nv_draws, scale, &l.window, surface)
                        | l.native.dot_cycles.update_draws(dc_draws, scale, &l.window, surface)
                })
            {
                return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
            }
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if !self.state.materials_checked {
            self.state.materials_checked = true;
            let device_type = self.host.gpu.as_ref().map(|(gpu, _)| gpu.adapter.get_info().device_type);
            let transparent = self.host.options.transparent;
            let window_backdrop = self.host.app.rt().window_backdrop();
            let found = !self.host.app.rt().paint.windows_material_draws().is_empty();
            let has_native_views = !self.host.app.rt().native_views().is_empty();
            let high_contrast = self.host.app.rt().system_contrast().is_some();
            if let Some(l) = self.host.win.as_mut()
                && (found || l.native.materials.native())
            {
                let mut effects = crate::system_material::windows::current_policy();
                effects.high_contrast |= high_contrast;
                let hwnd = crate::platform::win32::hwnd(&l.window).map(|h| h as isize);
                let inputs = crate::system_material::windows::MaterialInputs {
                    transparent,
                    build: crate::platform::win32::dark_mode::windows_build(),
                    swapchain: crate::render::Gpu::dx12_swapchain_kind(),
                    alpha_mode: l.surface.is_some().then_some(l.config.alpha_mode),
                    cpu_painter: l.native.mode.cpu_draws(),
                    renderer_kind: self.host.app.rt().renderer_kind(),
                    device_type,
                    window_backdrop,
                    mode: l.native.materials.mode(),
                    has_handover: l.native.mode.handover().is_some(),
                    composition_topmost: self.host.windows_window.composition_topmost,
                    has_native_views,
                    effects,
                };
                let native = &mut l.native;
                if native.materials.update(hwnd, inputs, found, native.mode.handover_mut()) {
                    return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
                }
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.host.prepare_wayland_material_blur() {
            self.state.ran_loop_step = false;
            self.state.looped = None;
            let more = self.host.app.frame(0.0);
            info.runtime_animating |= more;
            info.animating |= more;
        }
        if self.needs_reblend() {
            return PostStepCheck::Reacquire(ReacquireReason::Reblend);
        }
        #[cfg(target_os = "macos")]
        if self.needs_copy_src_upgrade() {
            return PostStepCheck::Reacquire(ReacquireReason::SurfaceUsage);
        }
        PostStepCheck::Keep
    }

    fn prepare_reacquire(&mut self, reason: ReacquireReason, info: &mut StepInfo) -> bool {
        match reason {
            #[cfg(any(test, target_os = "macos", all(target_os = "windows", feature = "windows-system-material")))]
            ReacquireReason::NativeMaterials => {
                // Rebuild with the updated native-materials state before acquiring the replacement drawable.
                #[cfg(target_os = "macos")]
                {
                    let native = self.host.win.as_ref().is_some_and(|l| l.native.materials.native());
                    if self.host.app.rt().paint.native_materials() == native {
                        return true;
                    }
                    self.host.app.rt_mut().paint.set_native_materials(native);
                }
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                {
                    let native = self.host.win.as_ref().is_some_and(|l| l.native.materials.native());
                    self.host.app.rt_mut().paint.set_windows_acrylic_materials(native);
                }
                #[cfg(not(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material"))))]
                self.host.app.rt_mut().paint.set_native_materials(true);
                self.state.ran_loop_step = false;
                self.state.looped = None;
                let more = self.host.app.frame(0.0);
                info.runtime_animating |= more;
                info.animating |= more;
                true
            }
            ReacquireReason::Reblend => {
                let _ = info;
                self.reblend_surface()
            }
            #[cfg(not(target_arch = "wasm32"))]
            ReacquireReason::ContentResize => true,
            #[cfg(target_os = "macos")]
            ReacquireReason::SurfaceUsage => self.upgrade_copy_src(),
            #[cfg(all(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"), not(target_os = "macos")))]
            ReacquireReason::SurfaceUsage => true,
        }
    }

    fn on_drawable_dropped(&mut self) {
        self.host.note_frame_texture_released();
    }

    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        if let Some(fid) = self.state.encoded_present_frame_id.take() {
            let was_pose = self.state.pose_plan.take().is_some();
            self.host.retire_failed_retained_frame(fid, was_pose, crate::present::PoseRejectReason::SubmitFailed);
        }
        self.state.frame_scope.end();
        if missed == Missed::Unconfigured {
            self.host.missed_frame(Missed::Unconfigured, stepped);
            return;
        }
        if self.state.hidden {
            if let Some(l) = self.host.win.as_mut() {
                l.first_frame.missed();
                l.backoff_step(BackoffEvent::HiddenMissed {
                    preparing: l.first_frame.deadline().is_some(),
                    now: crate::time::now(),
                });
            }
            crate::haptics::flush_live(self.host.app.rt_mut(), false);
            self.host.frame_reports.skipped(crate::frame::encoded::skip_from_missed(missed));
            return;
        }
        #[cfg(target_os = "macos")]
        if missed == Missed::Timeout {
            match self.state.timeout_cause.take() {
                Some(TimeoutCause::SlotBusy) => {
                    #[cfg(feature = "frame-profile")]
                    crate::frame::live_log::slot_busy();
                    self.host.handle_macos_slot_pressure(
                        self.state.target,
                        self.state.urgent_admitted,
                        stepped,
                    );
                    return;
                }
                Some(TimeoutCause::NextDrawableNil) => {
                    #[cfg(feature = "frame-profile")]
                    crate::frame::live_log::next_drawable_nil();
                    if let Some(l) = self.host.win.as_mut() {
                        l.native.slot_wake.note_slot_busy(
                            self.state.target,
                            self.state.urgent_admitted,
                        );
                    }
                    self.host.missed_frame_with_log(missed, stepped, false);
                    return;
                }
                Some(TimeoutCause::Other) | None => {}
            }
        }
        self.host.missed_frame(missed, stepped);
    }

    fn sync_after_step(&mut self, info: &mut StepInfo) {
        #[cfg(target_os = "macos")]
        self.state.shown.take();
        let now = self.state.now.unwrap_or_else(crate::time::now);
        let menu_scheme = self.host.effective_menu_scheme();
        let Some(l) = self.host.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        if !self.state.hidden && (self.host.app.rt().has_pending_after_presented() || self.host.app.rt().wants_present_feedback()) && l.native.present.is_some()
            && let Some(log) = l.native.present_log.as_ref() { log.set_after_presented_active(true); }
        l.backoff_step(BackoffEvent::Presented);
        if self.state.hidden { l.hidden_pace.rendered(now); }
        let (update_ms, report_started) = quiet_adjusted_timing(now, crate::time::now(), self.state.quiet_step);
        info.update_ms = update_ms;
        self.state.report_started = Some(report_started);
        self.state.profile.mark_built();
        sync_platform_core(l, self.host.app.rt_mut(), &mut self.host.secure_input, &mut self.host.ime, self.host.ime_waits, &self.host.clipboard, menu_scheme);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.host.sync_wayland_drop();
        #[cfg(target_os = "macos")]
        self.record_copy_src_usage();
    }

    fn prepare_render(&mut self, drawable: wgpu::SurfaceTexture, info: &mut StepInfo) -> RenderPrep<PreparedWindowFrame> {
        let prep = prepare_window_render(self.host, drawable, self.state.corners, self.state.looped.as_ref(), self.state.pose_plan.take(), &mut self.state.profile, info);
        if let RenderPrep::Ready(ref p) = prep {
            self.state.encoded_present_frame_id = p.encoded_present_frame_id;
        }
        prep
    }

    fn render(&mut self, prepared: &mut PreparedWindowFrame, info: &StepInfo) -> bool {
        let out = render_window_frame(self.host, prepared, self.state.corners, &mut self.state.profile, info);
        if out.gpu_failed && let Some(fid) = prepared.encoded_present_frame_id.take() {
            self.state.encoded_present_frame_id = None;
            self.host.retire_failed_retained_frame(fid, prepared.pose_only, crate::present::PoseRejectReason::SurfaceOrDeviceLost);
        }
        out.comp_animating
    }

    fn submit_and_present(&mut self, prepared: PreparedWindowFrame, info: &StepInfo) -> Instant {
        submit_and_present_window(self.host, prepared, self.state.looped.as_ref(), &mut self.state.profile, &mut self.state.encoded, &mut self.state.drawable, &mut self.state.present_returned, &mut self.state.encoded_present_frame_id, #[cfg(target_os = "macos")] self.state.transactional, info)
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.host.clock), self.host.app.rt_mut())
    }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        if self.host.poll_gpu_loss() { return; }
        let now = self.state.now.unwrap_or(submitted);
        if self.host.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost()) {
            self.state.frame_scope.end();
            #[cfg(target_os = "windows")]
            self.host.on_resize_sync_event(crate::window::win32::resize_sync::Event::DeviceLost);
            if let Some(fid) = self.state.encoded_present_frame_id.take() {
                self.host.retire_failed_retained_frame(fid, self.state.frame_decision == crate::window::surface::FrameDecision::PoseOnly, crate::present::PoseRejectReason::SurfaceOrDeviceLost);
            }
            self.host.reset_frame_presented(); self.host.note_retained_present_device_lost();
            self.host.cancel_window_after_presented();
            let outcome = if let Some(l) = self.host.win.as_mut() {
                #[cfg(target_os = "windows")]
                l.native.slot.reset();
                #[cfg(target_os = "macos")]
                l.native.slot_wake.detach_surface(l.surface.as_ref());
                l.stop_pacing();
                self.host.meter.set_pacing(l.pacing_state(false));
                apply_lost_present_core(
                    &mut l.surface_retries,
                    crate::render::Gpu::env_fallback_policy(),
                    crate::gpu::fallback::software_fallback_available(),
                    &mut l.surface_ok,
                    &mut l.presented,
                    &mut l.backoff,
                    &mut self.host.frame_reports,
                    &mut self.host.idle,
                    now,
                )
            } else {
                self.host.idle = true;
                self.host.frame_reports.skipped(crate::FrameSkip::Surface);
                LostPresent::Retry
            };
            crate::haptics::flush_live(self.host.app.rt_mut(), false);
            if outcome == LostPresent::GiveUp {
                let _ = self.host.replace_lost_surface();
            }
            return;
        }
        crate::haptics::flush_live(self.host.app.rt_mut(), !self.state.hidden);
        self.host.meter.presented();
        if !self.state.hidden { self.host.note_desktop_frame_presented(now, submitted); }
        #[cfg(target_os = "macos")]
        if let Some(l) = self.host.win.as_mut() {
            l.native.copy_src.note_presented(self.state.used_copy_src);
            l.redraw_step(RedrawEvent::DrewOutsidePaint);
            if let Some(pacing) = &mut l.native.pacing { pacing.presented(submitted); }
            l.note_frame_submitted(self.state.drawable, self.state.target, submitted.saturating_duration_since(self.state.report_started.unwrap_or(now)), self.state.hidden, self.state.live_resize, self.state.transactional);
            // A display link that couldn't be made while the displays slept: they're back.
            if !self.state.hidden && l.native.pacing.is_none() && !self.host.pacing_waits {
                l.native.pacing = crate::platform::display_link::DisplayLink::retry(&l.window, self.host.frame_wake.clone())
                    .map(|p| self.host.pacing_config.apply(p));
            }
        }
        self.state.frame_scope.end();
        let cache = if self.state.ran_loop_step { crate::FrameCacheCounts::default() } else { self.host.app.rt().cache_counts() };
        self.host.frame_reports.set_cache_counts(cache);
        let report_started = self.state.report_started.unwrap_or(now);
        let frame_seq = self.host.frame_reports.drawn_with_present(self.state.encoded, self.state.present_returned, info.presents_at, report_started, info.update_ms, self.state.urgent_admitted);
        if crate::render::residency_tracking_enabled() && let Some((_, renderer)) = &self.host.gpu {
            super::super::gpu_loss::publish_frame_gpu_snapshots_if_enabled(renderer, self.host.app.rt(), &self.host.native_handle);
        }
        self.host.app.inspect_frame();
        let drawable = self.state.drawable; self.host.note_retained_frame_encoded_id(self.state.encoded_present_frame_id.take(), frame_seq, drawable, info.presents_at);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if !self.state.hidden && self.host.wayland && let Some(seq) = drawable {
            self.host.rearm_window_wayland_presentation(seq);
        }
        let after_ids = if self.state.hidden { Vec::new() } else { self.host.app.rt_mut().take_after_presented() };
        if !after_ids.is_empty() {
            let wait = {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                { drawable.filter(|_| self.host.wayland).map_or(crate::frame::after_presented::WaitKind::NextTurn { ready: false }, crate::frame::after_presented::WaitKind::WaylandPresentation) }
                #[cfg(target_os = "macos")]
                { drawable.filter(|_| self.host.win.as_ref().is_some_and(|l| l.native.present.is_some())).map_or(crate::frame::after_presented::WaitKind::NextTurn { ready: false }, crate::frame::after_presented::WaitKind::Drawable) }
                #[cfg(target_os = "windows")]
                { drawable.map_or(crate::frame::after_presented::WaitKind::NextTurn { ready: false }, crate::frame::after_presented::WaitKind::Drawable) }
                #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
                { crate::frame::after_presented::WaitKind::NextTurn { ready: false } }
            };
            self.host.record_window_presented(after_ids, Some(wait));
        }
        if let (Some(frame_seq), Some(drawable_seq)) = (frame_seq, drawable) {
            #[cfg(target_os = "macos")]
            {
                let mut comps = Vec::new();
                self.host.frame_presented.push_and_drain_with(drawable_seq, frame_seq, |seq, at| {
                    comps.push((seq, crate::frame::present_time::metal_drawable_outcome(at)));
                });
                self.host.apply_drawable_after_presented(&comps);
            }
            #[cfg(target_os = "windows")]
            self.host.frame_presented.push_pending(drawable_seq, frame_seq);
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            self.host.frame_presented.push_pending(drawable_seq, frame_seq);
            #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
            let _ = (frame_seq, drawable_seq);
        }
        #[cfg(target_os = "macos")]
        if (self.host.after_presented.has_pending_drawable() || self.host.app.rt().has_pending_present_confirmations()) && !self.host.frame_presented.has_pending() {
            self.host.drain_macos_after_presented_only();
        }
        #[cfg(target_os = "windows")]
        if self.host.frame_presented.has_pending() || self.host.after_presented.has_pending_drawable() || self.host.app.rt().has_pending_present_confirmations() {
            self.host.poll_dxgi_present();
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.host.frame_presented.has_pending() || self.host.after_presented.has_in_flight_wayland_presentation() || self.host.app.rt().has_pending_present_confirmations() {
            self.host.poll_wayland_present();
        }
        let trace_drawable = if cfg!(target_os = "macos") { drawable } else { None };
        if self.host.record_trace_frame(now, submitted, self.state.target, trace_drawable) {
            return;
        }
        let window_moving = self.host.window_motion_moving();
        let trace_frames = self.host.has_trace_frames();
        let Some(l) = self.host.win.as_mut() else { return };
        // A poll asking for the next frame (`wake_after(Duration::ZERO)`) keeps a running display
        // link going; without one its timer waits a frame in `wake_deadline`.
        let next_tick = l.next_tick(now).filter(|_| !self.state.hidden);
        let async_pending = self.host.gpu.as_ref().is_some_and(|(_, r)| r.async_pipelines_pending());
        let swap = l.surface.as_ref().map_or(0, crate::window::surface::configure::generation);
        let surface = crate::window::surface::PresentedSurface { swap, has_alpha: l.alpha.is_some(), corners: self.state.corners };
        let rests = !self.state.hidden && !async_pending && !trace_frames && swap != 0;
        self.host.idle = Presented::settle_surface(
            &mut l.presented,
            self.host.app.rt(),
            &l.config,
            surface,
            info.animating || window_moving || self.host.app.rt().retained_present_animating(),
            next_tick,
            rests,
            self.host.app.compositor_draws_own(),
        );
        // A drawn frame asks for nothing: it only puts the rest off.
        if !self.state.hidden { let _ = rest::step(&mut self.host.rest, RestEvent::Drew { now, low: rest::low_memory() }); }
        #[cfg(target_os = "macos")]
        self.settle_launch_drawables(now);
        let Some(l) = self.host.win.as_mut() else { return };
        if !self.state.hidden && (!self.host.idle || trace_frames) {
            // Without a running display link, macOS hands out drawables faster than the
            // display shows them, so a timer paces the next frame instead of the loop.
            #[cfg(target_os = "macos")]
            if !crate::platform::display_link::DisplayLink::start_slot(&mut l.native.pacing, &l.window) { l.backoff_step(BackoffEvent::At(now + TIMER_FRAME)); }
            #[cfg(not(target_os = "macos"))]
            l.request_redraw();
            self.host.meter.set_pacing(l.pacing_state(true));
        } else if self.state.hidden {
            l.stop_pacing();
            self.host.meter.set_pacing(l.pacing_state(false));
        } else {
            l.coast_pacing();
            self.host.meter.set_pacing(l.pacing_state(false));
        }
        self.state.profile.flush(self.host, info.animating, next_tick);
        // A frame change this frame's commit asked for starts with the layout springs it
        // started, which have shown a step unless they held for the window; the next frame
        // moves it. While the user drags the edge, it waits until they let go.
        if !self.state.hidden && !self.state.live_resize {
            #[cfg(target_os = "macos")] let frame_time = self.state.frame_time.unwrap_or(now);
            #[cfg(not(target_os = "macos"))] let frame_time = self.state.target.unwrap_or(now);
            self.host.latch_post_frame_requests(frame_time);
        }
    }
}

/// A loop-only step for the frame presented at `at` (`Runtime::loop_step`): the instances it
/// wrote and the seconds it stepped, or why it takes an ordinary frame. The frame clock takes
/// the step only when the runtime does.
fn loop_step(clock: &mut FrameClock, rt: &mut RuntimeCore, at: Instant) -> Result<(Vec<u32>, f64), &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    let patched = rt.loop_step(dt)?;
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok((patched, dt))
}
