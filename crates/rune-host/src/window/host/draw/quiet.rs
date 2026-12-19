//! Step-before-acquire (`Gate::QuietTimer`) frame helpers for resting timers, resting
//! producer-only app wakes (`QuietOrigin::App`), and untouched `DisplayTick` wakes (`WindowFrame`),
//! shared with `draw/frame.rs` and `draw/quiet_app.rs`.

use super::*;

thread_local! {
    static LOOP_PATCHED_SCRATCH: std::cell::RefCell<Vec<u32>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the UI-thread persistent `loop_step` patched-indices buffer (preserving capacity).
#[inline]
#[doc(hidden)] pub fn take_loop_patched_scratch() -> Vec<u32> {
    LOOP_PATCHED_SCRATCH.with(|buf| {
        let mut out = std::mem::take(&mut *buf.borrow_mut());
        out.clear();
        out
    })
}

/// Recycles a `loop_step` patched-indices buffer back into the UI-thread scratch slot (bounded).
#[inline]
#[doc(hidden)] pub fn recycle_loop_patched_scratch(mut buf: Vec<u32>) {
    buf.clear();
    if buf.capacity() > 0 && buf.capacity() <= 4096 {
        LOOP_PATCHED_SCRATCH.with(|slot| {
            let mut slot = slot.borrow_mut();
            if buf.capacity() > slot.capacity() {
                *slot = buf;
            }
        });
    }
}

/// A loop-only step for the frame presented at `at` (`Runtime::loop_step`): the instances it
/// wrote and the seconds it stepped, or why it takes an ordinary frame. The frame clock takes
/// the step only when the runtime does.
///
/// Bracketed in [`crate::frame::profile::Phase::Paint`] so `FrameDecision::LoopOnly` instance
/// patching attributes to `FrameStage::Paint` instead of uninstrumented `FrameStage::Runtime`.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub fn loop_step(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
) -> Result<(Vec<u32>, f64), &'static str> {
    let mut patched = Vec::new();
    let dt = loop_step_into(clock, rt, at, &mut patched)?;
    Ok((patched, dt))
}

/// Zero-allocation steady-state variant of `loop_step` filling caller-owned `patched`.
#[doc(hidden)] pub fn loop_step_into(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
    patched: &mut Vec<u32>,
) -> Result<f64, &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    {
        let _paint = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Paint);
        rt.loop_step_into(dt, patched)?;
    }
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok(dt)
}

/// Resolved frame-path decision produced by [`resolve_pose_frame_decision`] for
/// `WindowFrame::gate`.
#[doc(hidden)] pub struct ResolvedPoseDecision {
    #[doc(hidden)] pub decision: crate::window::surface::FrameDecision,
    #[doc(hidden)] pub app_wake_pending: bool,
    #[doc(hidden)] pub pose_touch: crate::window::surface::TouchKind,
    #[doc(hidden)] pub has_active_retained: bool,
    #[doc(hidden)] pub runtime_pose: Result<(), crate::present::PoseRejectReason>,
    #[doc(hidden)] pub pre_polled: bool,
}

/// Evaluates `FrameDecision` for a window frame, pre-polling a due non-mutating `poll` timer or
/// pure `app_wake_pending` before disarming an armed `PoseOnly` retained layer while failing
/// closed on `TouchKind::Other` and whenever `pre_poll_for_pose` reports `needs_full`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_pose_frame_decision(
    app: &mut dyn super::super::WindowApp,
    app_woken: &crate::window::WakeGate,
    mut loop_gate: crate::window::surface::LoopGate,
    touch: crate::window::surface::TouchKind,
    compositor_draws_own: bool,
    srgb_matches: bool,
    virtual_clock: bool,
) -> ResolvedPoseDecision {
    let has_active_retained = app.rt().has_active_retained_layers();
    if !has_active_retained {
        let has_busy_retained = app.rt().has_busy_retained_layers();
        let decision = crate::window::surface::decide_frame_path(
            loop_gate,
            crate::window::surface::PoseGate {
                touch,
                has_active_retained: false,
                has_busy_retained,
                runtime_allows_pose: false,
                compositor_draws_own,
                srgb_matches,
            },
        );
        return ResolvedPoseDecision {
            decision,
            app_wake_pending: loop_gate.app_wake_pending,
            pose_touch: touch,
            has_active_retained: false,
            runtime_pose: Err(crate::present::PoseRejectReason::NoArmedLayer),
            pre_polled: false,
        };
    }
    let host_clean_except_wake = !loop_gate.hidden
        && !loop_gate.live_resize
        && !loop_gate.tracing
        && !loop_gate.window_frame_pending
        && !loop_gate.frame_moving
        && !loop_gate.compositor_animating
        && !loop_gate.native_blocking
        && !compositor_draws_own
        && srgb_matches
        && !virtual_clock;
    let pose_touch = touch;
    let touch_ok = matches!(
        pose_touch,
        crate::window::surface::TouchKind::Untouched | crate::window::surface::TouchKind::WheelOnly
    );
    let can_drain_app_wake = loop_gate.app_wake_pending && !app.has_updates();
    let mut pre_polled = false;
    let mut pre_poll_needs_full = false;
    if host_clean_except_wake
        && touch_ok
        && (!loop_gate.app_wake_pending || can_drain_app_wake)
        && app.rt().can_pre_poll_for_pose(can_drain_app_wake)
    {
        if can_drain_app_wake {
            app_woken.clear();
        }
        let needs_full = app.driver(|rt, drv| rt.pre_poll_for_pose(drv));
        pre_polled = true;
        pre_poll_needs_full = needs_full;
        if !needs_full && !app.has_updates() && !app_woken.is_pending() {
            loop_gate.app_wake_pending = false;
        } else if can_drain_app_wake {
            loop_gate.app_wake_pending = true;
        }
    }
    let has_busy_retained = app.rt().has_busy_retained_layers();
    let runtime_pose = if pre_poll_needs_full {
        Err(crate::present::PoseRejectReason::UnrelatedDirtyOrCommit)
    } else {
        app.rt().can_pose_only_frame()
    };
    let decision = crate::window::surface::decide_frame_path(
        loop_gate,
        crate::window::surface::PoseGate {
            touch: pose_touch,
            has_active_retained: true,
            has_busy_retained,
            runtime_allows_pose: runtime_pose.is_ok(),
            compositor_draws_own,
            srgb_matches,
        },
    );
    ResolvedPoseDecision {
        decision,
        app_wake_pending: loop_gate.app_wake_pending,
        pose_touch,
        has_active_retained: true,
        runtime_pose,
        pre_polled,
    }
}

/// Whether an untouched pacing redraw may enter `Gate::QuietTimer` (`quiet_tick`) to step before
/// acquiring a drawable.
///
/// Never hijacks [`crate::window::surface::FrameDecision::PoseOnly`] or active scroll coasting
/// (`AnimSource::SCROLL` / wheel ease / momentum / glide): coasting frames route straight to
/// `Gate::Draw` (preserving `loop_step` for valid `cycles.scrolls` and avoiding `QuietTimer`'s
/// `PassiveShapeMode::Hold` + full `Presented::instances_digest` + post-acquire rebuild).
#[inline]
#[doc(hidden)] pub fn quiet_tick_eligible(
    rt: &RuntimeCore,
    frame_decision: crate::window::surface::FrameDecision,
    host_ready: bool,
    renderer_srgb: bool,
) -> bool {
    let virtual_fill_sole = rt.virtual_fill_sole_pending();
    host_ready
        && frame_decision != crate::window::surface::FrameDecision::PoseOnly
        && !rt.has_active_scroll_coast()
        && !rt.paint.has_compositor_markers()
        && rt.live_visible()
        && !rt.has_pending_input()
        && (!rt.stale() || virtual_fill_sole)
        && !rt.live_pending()
        && !rt.has_pending_frame_captures()
        && !rt.has_pending_subtree_captures()
        && !rt.has_pending_after_presented()
        && renderer_srgb == rt.srgb_blend()
}

/// Explicit pre-acquire `quiet_tick` mode for one window frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum QuietTick { #[default] Off, Active, SoleVirtualFill }
impl QuietTick { #[inline] #[doc(hidden)] pub const fn is_active(self) -> bool { !matches!(self, Self::Off) } }

/// Pacing and redraw action selected by [`settle_unchanged_core`] after an unchanged
/// `Gate::QuietTimer` frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UnchangedPacing {
    /// Keep pacing active (`DisplayLink::start_slot` / fallback timer on macOS, `request_redraw`
    /// elsewhere; also requests an immediate redraw on macOS if dirty/pending input arrived).
    KeepActive { request_immediate_redraw: bool },
    /// Transition active `DisplayTick` pacing to coasting (macOS) or stopped (elsewhere).
    CoastToIdle,
    /// Stop pacing after a resting timer/app quiet check (respecting `deferred` on macOS).
    StopQuiet,
}

/// Window-neutral post-unchanged settlement shared by [`WindowFrame::handle_unchanged`] and unit
/// tests, unifying `keep_active` and `!async_pending` resting parity with `settle_window_frame`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn settle_unchanged_core(
    presented: &mut Option<Presented>, idle_out: &mut bool, rt: &RuntimeCore,
    animating: bool, window_moving: bool, next_tick: Option<Instant>,
    gesture_active: bool, trace_frames: bool, hidden: bool, async_pending: bool,
    surface_swap: u64, no_pose_plan: bool, composed: bool, quiet_tick: bool,
) -> (UnchangedPacing, bool) {
    settle_unchanged_core_with_hold(presented, idle_out, rt, animating, window_moving, next_tick, gesture_active, false, trace_frames, hidden, async_pending, surface_swap, no_pose_plan, composed, quiet_tick)
}

/// Like [`settle_unchanged_core`], also keeping pacing active when `preserve_hold` is true on a
/// `quiet_tick == false` timer/app wake (used for an active macOS unphased scroll grace hold).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn settle_unchanged_core_with_hold(
    presented: &mut Option<Presented>, idle_out: &mut bool, rt: &RuntimeCore,
    animating: bool, window_moving: bool, next_tick: Option<Instant>,
    gesture_active: bool, preserve_hold: bool, trace_frames: bool, hidden: bool,
    async_pending: bool, surface_swap: u64, no_pose_plan: bool, composed: bool, quiet_tick: bool,
) -> (UnchangedPacing, bool) {
    let (idle, keep_active) = super::settle::evaluate_window_keep_active(
        rt, animating, window_moving, next_tick,
        (quiet_tick && gesture_active) || preserve_hold, trace_frames,
    );
    let rests = super::settle::window_frame_rests(
        hidden,
        async_pending,
        trace_frames,
        surface_swap,
        no_pose_plan,
    );
    if !hidden && keep_active {
        *idle_out = idle;
        // Preserve `Presented::valid` when still resting (e.g. a gesture pacing hold) since no
        // present ran and the front buffer matches, keeping parity with `Presented::settle_with_policy`.
        if !(idle && rests && !composed) {
            Presented::clear_valid(presented);
        }
        let request_immediate_redraw =
            rt.stale() || rt.has_pending_input() || rt.keys_queued() || rt.drag_ends_pending();
        return (
            UnchangedPacing::KeepActive {
                request_immediate_redraw,
            },
            false,
        );
    }
    if quiet_tick {
        if !hidden {
            if rests && !composed {
                Presented::mark_valid(presented);
            } else {
                Presented::invalidate(presented);
            }
            *idle_out = true;
            (UnchangedPacing::CoastToIdle, true)
        } else {
            Presented::invalidate(presented);
            (UnchangedPacing::StopQuiet, false)
        }
    } else {
        if !hidden && rests && !composed {
            Presented::mark_valid(presented);
        } else if !rests || composed {
            Presented::invalidate(presented);
        }
        if !hidden {
            *idle_out = true;
        }
        (UnchangedPacing::StopQuiet, false)
    }
}

impl WindowFrame<'_> {
    /// Skips an untouched `DisplayTick` when an armed `PoseOnly` or idle compositor frame has no work.
    #[doc(hidden)] pub fn try_skip_idle_armed_pose_tick(&mut self, lg: crate::window::surface::LoopGate, urgent: bool, comp_own: bool, srgb_ok: bool, vclock: bool) -> bool {
        self.try_skip_idle_gesture_display_tick(lg, urgent, comp_own, srgb_ok, vclock)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn select_quiet_or_draw(
        &mut self,
        tracing: bool,
        untouched: bool,
        app_wake_pending: bool,
        native_blocking: bool,
        window_frame_pending: bool,
        frame_moving: bool,
        urgent_admitted: bool,
    ) -> Gate {
        let hidden = self.state.hidden;
        let live_resize = self.state.live_resize;
        let quiet_origin = self
            .host
            .win
            .as_mut()
            .and_then(|l| l.timer_frame.take_quiet_origin());
        #[cfg(target_os = "macos")]
        let _ = native_blocking;
        #[cfg(target_os = "macos")]
        let quiet_native_blocking = self.host.win.as_ref().is_some_and(|l| self.macos_quiet_native_blocking(l));
        #[cfg(not(target_os = "macos"))]
        let quiet_native_blocking = native_blocking;
        // Only a timer or proven resting producer-only app invalidation woke the window, or an
        // untouched `DisplayTick` arrived with no new input/app work: step before acquiring a
        // drawable so an unchanged frame (0 px movement) never calls `nextDrawable()` or presents
        // a duplicate frame.
        let quiet_timer_or_app = self.quiet_gate_eligible(
            quiet_origin,
            hidden,
            live_resize,
            tracing,
            window_frame_pending,
            frame_moving,
            quiet_native_blocking,
            app_wake_pending,
            urgent_admitted,
        );
        let quiet_tick = if quiet_timer_or_app {
            false
        } else {
            let virtual_clock = self.host.virtual_clock_enabled();
            if let (Some(l), Some((_, renderer))) = (self.host.win.as_ref(), self.host.gpu.as_ref())
            {
                quiet_tick_eligible(
                    self.host.app.rt(),
                    self.state.frame_decision,
                    untouched
                        && !app_wake_pending
                        && !urgent_admitted
                        && !hidden
                        && !self.resizing
                        && (!live_resize || self.quiet_surface_matches_window(l))
                        && !tracing
                        && !virtual_clock
                        && !quiet_native_blocking
                        && l.surface_ok
                        && l.swap_generation() != 0
                        && Presented::has_shown(&l.presented)
                        && !self.host.app.compositor_animating()
                        && !self.host.app.compositor_draws_own()
                        && !window_frame_pending
                        && !frame_moving
                        && ((self.from_display_tick && self.may_skip_native_present(l))
                            || (!renderer.async_pipelines_pending()
                                && self.desktop_quiet_redraw(l))
                            || (self.host.app.rt().virtual_fill_sole_pending()
                                && self.may_skip_native_present(l)
                                && !self.host.in_unsolicited_os_paint()))
                        && !(self.host.wide_color_depth != self.host.app.rt().wide_color_depth()
                            && crate::window::is_wide_color_config(&l.config)),
                    renderer.srgb_blend(),
                )
            } else {
                false
            }
        };
        let Some(l) = self.host.win.as_mut() else {
            return Gate::Skip;
        };
        if (quiet_timer_or_app || quiet_tick)
            && self.state.frame_decision != crate::window::surface::FrameDecision::PoseOnly
        {
            self.state.quiet_origin = quiet_timer_or_app.then_some(quiet_origin).flatten();
            self.state.quiet_tick = if !quiet_tick { QuietTick::Off }
                else if self.host.app.rt().virtual_fill_sole_pending() { QuietTick::SoleVirtualFill }
                else { QuietTick::Active };
            #[cfg(target_os = "macos")]
            if !self.state.live_resize { l.set_live_resize(false); }
            l.backoff_step(BackoffEvent::Lapsed);
            #[cfg(target_os = "macos")]
            {
                let nd =
                    Self::wants_native_dot_cycles(self.state.hidden, self.host.app.rt(), tracing)
                        && !l.native.carets.setup_failed();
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
            Gate::QuietTimer
        } else {
            #[cfg(target_os = "macos")]
            if self.state.deferred && l.native.pacing.is_some() {
                let _dl = StageGuard::enter(FrameStage::DisplayLink);
                crate::platform::display_link::DisplayLink::start_deferred_slot(
                    &mut l.native.pacing,
                    &l.window,
                );
            }
            #[cfg(target_os = "windows")]
            l.start_deferred_compositor_frame(crate::time::now());
            Gate::Draw
        }
    }

    fn desktop_quiet_redraw(&self, win: &Win) -> bool {
        desktop_quiet_redraw_eligible(
            cfg!(any(
                target_os = "windows",
                all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                )
            )),
            self.host.life.uncovered(),
            Presented::has_shown(&win.presented),
            self.may_skip_native_present(win),
            self.host.in_unsolicited_os_paint(),
        )
    }

    #[doc(hidden)] pub fn run_step_quiet(&mut self) -> StepInfo {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.host.frame_reports.latch_input();
        let now = crate::time::now();
        self.state.now = Some(now);
        self.host.app.rt_mut().host.window_resting = !self.state.live_resize
            && !self.host.window_motion_moving() && !self.host.window_motion_pending();
        let at = self.state.target.unwrap_or(now);
        #[cfg(target_os = "macos")]
        {
            self.state.frame_time = Some(at);
        }
        let edr_changed = self.host.flush_edr_for_frame();
        let shaders_changed = self.host.flush_element_shader_statuses();
        if edr_changed || shaders_changed {
            self.state.frame_decision = crate::window::surface::FrameDecision::Full;
        }
        #[cfg(target_os = "windows")]
        let opaque_due = !self.state.quiet_tick.is_active()
            && self
                .host
                .win
                .as_ref()
                .is_some_and(|l| l.native.under_alpha.opaque_due(now));
        #[cfg(not(target_os = "windows"))]
        let opaque_due = false;
        let step_mode = quiet_step_passive_shape_mode(self.host.app.rt(), opaque_due);
        let (animating, dt) = crate::runtime::RuntimeCore::with_passive_shape_mode_in(
            self,
            |h| h.host.app.rt_mut(),
            step_mode,
            |h| {
                // When a versioned shape is dirty on a LoopOnly tick, try `loop_step` in `Live`
                // mode so same-length passive/active shapes splice atomically in place; any
                // decline restores `step_mode` cleanly and falls through to `clock_advance`.
                let use_loop =
                    h.state.frame_decision == crate::window::surface::FrameDecision::LoopOnly;
                let mut patched = take_loop_patched_scratch();
                let step = if use_loop {
                    if step_mode == crate::el::PassiveShapeMode::Hold
                        && h.host.app.rt().has_dirty_versioned_shape()
                    {
                        crate::runtime::RuntimeCore::with_passive_shape_mode_in(
                            h,
                            |h| h.host.app.rt_mut(),
                            crate::el::PassiveShapeMode::Live,
                            |h| loop_step_into(&mut h.host.clock, h.host.app.rt_mut(), at, &mut patched),
                        )
                    } else {
                        loop_step_into(&mut h.host.clock, h.host.app.rt_mut(), at, &mut patched)
                    }
                } else {
                    Err("")
                };
                match step {
                    Ok(dt) => {
                        h.state.ran_loop_step = true;
                        if !patched.is_empty() {
                            if let Some(prev) = h.state.looped.replace(patched) {
                                recycle_loop_patched_scratch(prev);
                            }
                        } else {
                            recycle_loop_patched_scratch(patched);
                        }
                        (h.host.app.rt().animating, dt)
                    }
                    Err(why) => {
                        recycle_loop_patched_scratch(patched);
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
        StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms: 0.0,
            presents_at: self.state.target,
        }
    }

    #[doc(hidden)] pub fn check_unchanged(&self, info: &StepInfo) -> bool {
        if !self.state.quiet_tick.is_active() {
            return self.quiet_is_unchanged(info);
        }
        let (Some(l), Some((_, renderer))) = (self.host.win.as_ref(), self.host.gpu.as_ref())
        else {
            return false;
        };
        self.check_shown_unchanged(l, renderer, self.state.quiet_tick == QuietTick::SoleVirtualFill)
    }

    pub(super) fn check_shown_unchanged(
        &self,
        l: &Win,
        renderer: &crate::render::Renderer,
        allow_sole_virtual_fill: bool,
    ) -> bool {
        let surface = quiet_app::presented_surface(l, self.state.corners);
        if !l.surface_ok || surface.swap == 0 || self.resizing
            || (self.state.live_resize && !self.quiet_surface_matches_window(l))
            || !self.may_skip_native_present(l)
        {
            return false;
        }
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        if l.has_pending_surface_resize() {
            return false;
        }
        #[cfg(all(target_os = "windows", feature = "media"))]
        if l.native.video_layers.needs_frame() {
            return false;
        }
        #[cfg(target_os = "macos")]
        if self.macos_quiet_native_blocking(l) {
            return false;
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if l.native.materials.native() {
            return false;
        }
        let rt = self.host.app.rt();
        self.state.looped.is_none()
            && !self.host.app.compositor_animating()
            && !self.host.app.compositor_draws_own()
            && !rt.paint.has_compositor_markers()
            && !rt.has_uncomposited_retained_frame()
            && renderer.srgb_blend() == rt.srgb_blend()
            && !(self.host.wide_color_depth != rt.wide_color_depth()
                && crate::window::is_wide_color_config(&l.config))
            && l.presented.as_ref().is_some_and(|p| {
                p.unchanged_tick_surface_with(rt, &l.config, surface, allow_sole_virtual_fill)
            })
    }

    #[doc(hidden)] pub fn handle_unchanged(&mut self, info: &StepInfo) {
        let exact = self.host.win.as_ref().and_then(|l| l.presented.as_ref())
            .is_some_and(|p| p.exact_instances_match(self.host.app.rt()));
        if exact { self.host.app.rt_mut().restore_unchanged_upload_prefix(); }
        else { self.host.app.rt_mut().invalidate_upload_prefix(); }
        let _ = self.host.app.rt_mut().take_urgent_frame();
        let _ = self.host.app.rt_mut().take_hold_frame();
        let menu_scheme = self.host.effective_menu_scheme();
        #[cfg(target_os = "windows")]
        let defer_win32_ime = !self.host.ime_waits && !self.host.app.rt().has_secure_focus();
        #[cfg(not(target_os = "windows"))]
        let defer_win32_ime = false;
        #[cfg(target_os = "windows")]
        {
            self.state.win32_ime = if defer_win32_ime {
                reacquire::DeferredIme::Pending
            } else {
                reacquire::DeferredIme::None
            };
        }
        let Some(l) = self.host.win.as_mut() else { return };
        sync_platform_core(l, self.host.app.rt_mut(), &mut self.host.secure_input, &mut self.host.ime, self.host.ime_waits || defer_win32_ime, &self.host.clipboard, menu_scheme);
        crate::haptics::flush_live(self.host.app.rt_mut(), !self.state.hidden);
        if let Some((gpu, renderer)) = &mut self.host.gpu {
            crate::frame::host_step::watch_element_shaders(renderer, gpu, self.host.app.rt_mut());
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.host.sync_wayland_drop();
        let now = self.state.now.unwrap_or_else(crate::time::now);
        let pacing_code = self.host.frame_reports.wanted().then(|| self.current_pacing_code());
        let (window_moving, composed, trace_frames) = (self.host.window_motion_moving(), self.host.app.compositor_draws_own(), self.host.has_trace_frames());
        let async_pending = self.host.gpu.as_ref().is_some_and(|(_, r)| r.async_pipelines_pending());
        gpu_telemetry::drain_display_link_gate_skips(self.host);
        gpu_telemetry::drain_macos_present_time_if_observed(self.host);
        let quiet_tick = self.state.quiet_tick.is_active();
        let gesture_active = quiet_tick && self.gesture_keeps_pacing_active(now);
        #[cfg(target_os = "macos")]
        let unphased_hold = !quiet_tick && !self.state.deferred && self.unphased_scroll_keeps_pacing_active(now);
        #[cfg(not(target_os = "macos"))]
        let unphased_hold = false;
        let Some(l) = self.host.win.as_mut() else { return };
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if self.from_display_tick { l.redraw_step(RedrawEvent::DrewOutsidePaint); }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if quiet_tick || unphased_hold { l.unclaim_pacing(); }
        let (next_tick, surface_swap) = (l.next_tick(now).filter(|_| !self.state.hidden), l.swap_generation());
        let (action, settled_idle) = settle_unchanged_core_with_hold(
            &mut l.presented, &mut self.host.idle, self.host.app.rt(), info.animating,
            window_moving, next_tick, gesture_active, unphased_hold, trace_frames,
            self.state.hidden, async_pending, surface_swap, self.state.pose_plan.is_none(), composed, quiet_tick,
        );
        let pacing_moving = match action {
            UnchangedPacing::KeepActive {
                request_immediate_redraw,
            } => {
                self.schedule_quiet_keep_active(now, request_immediate_redraw);
                true
            }
            UnchangedPacing::CoastToIdle => {
                #[cfg(target_os = "macos")]
                l.coast_pacing();
                #[cfg(not(target_os = "macos"))]
                l.stop_pacing();
                false
            }
            UnchangedPacing::StopQuiet => {
                // When `deferred` is true, the link was already `Stopped` or `Coasting`: leave a
                // coasting countdown running without aborting or extending it.
                #[cfg(target_os = "macos")]
                if !self.state.deferred || self.state.hidden {
                    l.stop_pacing();
                }
                #[cfg(not(target_os = "macos"))]
                l.stop_pacing();
                false
            }
        };
        #[cfg(target_os = "windows")]
        if !self.state.hidden
            && !matches!(action, UnchangedPacing::KeepActive { request_immediate_redraw: true })
        {
            self.arm_win32_unchanged_cooldown(now);
        }
        if settled_idle {
            #[cfg(target_os = "macos")]
            self.settle_drawable_count_idle();
            if let Some((_, renderer)) = self.host.gpu.as_mut() {
                renderer.core.trim_unused_surfaces();
            }
        }
        if let Some(l) = self.host.win.as_ref() {
            self.host.meter.set_pacing(l.pacing_state(pacing_moving));
        }
        if let Some(buf) = self.state.looped.take() {
            recycle_loop_patched_scratch(buf);
        }
        self.state.frame_scope.end();
        if let Some(pacing_code) = pacing_code {
            stamp_unchanged_report(
                &mut self.host.frame_reports,
                self.state.pose_plan.is_some(),
                self.state.ran_loop_step,
                self.host.app.rt(),
                pacing_code,
            );
        }
        self.host.frame_reports.unchanged(self.state.target);
        self.host.a11y_turn.note_unchanged();
        #[cfg(target_os = "windows")]
        self.flush_deferred_win32_ime();
    }

    #[doc(hidden)] pub fn prepare_quiet_draw(&mut self) {
        if self.host.app.rt().has_dirty_versioned_shape() {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
            let started = crate::time::now();
            let repainted = {
                let _paint = StageGuard::enter(FrameStage::Paint);
                self.host.app.rt_mut().repaint_dirty_versioned_shapes()
            };
            if repainted {
                if let Some(buf) = self.state.looped.take() {
                    recycle_loop_patched_scratch(buf);
                }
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
        if let Some(l) = self.host.win.as_mut() {
            let live = crate::platform::macos::in_live_resize(&l.window);
            l.set_live_resize(macos_live_resize_transaction(self.state.hidden, live));
            if self.state.deferred && l.native.pacing.is_some() {
                let _dl = StageGuard::enter(FrameStage::DisplayLink);
                crate::platform::display_link::DisplayLink::start_deferred_slot(
                    &mut l.native.pacing,
                    &l.window,
                );
            }
        }
        #[cfg(target_os = "windows")]
        if let Some(l) = self.host.win.as_mut() {
            l.start_deferred_compositor_frame(crate::time::now());
        }
        crate::marks::mark_once(&FIRST_BUILD, "frame.first.build");
    }
}

/// Stamps canonical execution path, pacing code, and paint-pass count before
/// `FrameReports::unchanged`, matching `settle_window_frame`.
#[inline]
#[doc(hidden)] pub fn stamp_unchanged_report(
    reports: &mut crate::frame::encoded::FrameReports,
    pose_only: bool,
    ran_loop_step: bool,
    rt: &RuntimeCore,
    pacing_code: crate::frame::stage::FramePacingCode,
) {
    let (exec_path, paint_passes) =
        super::settle::resolve_stepped_exec_telemetry(pose_only, false, ran_loop_step, rt);
    reports.set_exec_path(exec_path);
    reports.set_pacing_code(pacing_code);
    reports.set_paint_passes(paint_passes);
}

/// Selects `PassiveShapeMode::Live` strictly when `WindowFrame::check_unchanged` is already
/// guaranteed to return `false` after stepping (`opaque_due` on Windows when `!quiet_tick`, or
/// active compositor markers), so `clock_advance` resolves passive `El::shape_with_rev` nodes in
/// one pass without forcing extra acquires/presents on speculative quiet frames.
#[inline]
#[doc(hidden)] pub fn quiet_step_passive_shape_mode(
    rt: &RuntimeCore,
    opaque_due: bool,
) -> crate::el::PassiveShapeMode {
    if opaque_due || rt.paint.has_compositor_markers() {
        crate::el::PassiveShapeMode::Live
    } else {
        crate::el::PassiveShapeMode::Hold
    }
}

/// Computes `(update_ms, report_started)` for `FrameReports::drawn_with_present`.
///
/// On `Gate::QuietTimer` frames that draw, the runtime stepped before `on_quiet_will_draw`
/// (`DisplayLink`) and `acquire`. Adding the recorded `quiet_step` duration to the post-acquire
/// span and shifting `report_started` back by `quiet_step` keeps both `update_ms` and
/// `encode_ms = (encoded - started) - update_ms` free of `DisplayLink` and `Acquire` waits.
#[doc(hidden)] pub fn quiet_adjusted_timing(
    post_acquire: Instant,
    sync_at: Instant,
    quiet_step: Option<std::time::Duration>,
) -> (f64, Instant) {
    let post_acquire_dur = sync_at.saturating_duration_since(post_acquire);
    match quiet_step {
        Some(quiet) => {
            let total_update = quiet.saturating_add(post_acquire_dur);
            let report_started = post_acquire.checked_sub(quiet).unwrap_or(post_acquire);
            (total_update.as_secs_f64() * 1000.0, report_started)
        }
        None => (post_acquire_dur.as_secs_f64() * 1000.0, post_acquire),
    }
}

/// Whether a non-display-tick desktop redraw (Windows or Wayland) may enter `Gate::QuietTimer`
/// (`quiet_tick`) before acquiring a swapchain drawable.
///
/// Admits requested active and resting (`self.host.idle == true`) non-expose redraws once a
/// frame has already been shown (`has_shown`), while failing closed on unsolicited OS/Wayland
/// redraws (`unsolicited_os_redraw`, such as Wayland configure commits or OS exposes arriving
/// while `Redraw::Idle`), Win32 `repaint_owed`, probing/cloaked slots, covered windows, and X11
/// (`may_skip_present`).
#[inline]
#[doc(hidden)] pub const fn desktop_quiet_redraw_eligible(
    desktop_non_macos: bool,
    uncovered: bool,
    has_shown: bool,
    may_skip_present: bool,
    unsolicited_os_redraw: bool,
) -> bool {
    desktop_non_macos && uncovered && has_shown && may_skip_present && !unsolicited_os_redraw
}

/// Post-step `WindowFrame::is_unchanged` predicate: a quiet timer or resting producer-only app
/// invalidation step can skip acquisition and presentation only when neither loop patching,
/// compositor animation/custom drawing, uncomposited retained layers, nor a blend change occurred
/// and the built frame still matches `presented` on the same swap-chain generation and surface.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn quiet_frame_unchanged(
    app: &dyn super::super::WindowApp,
    presented: Option<&Presented>,
    config: &rune_gpu::SurfaceConfiguration,
    renderer_srgb: bool,
    looped: bool,
    animating: bool,
    next_tick: Option<Instant>,
) -> bool {
    quiet_app::quiet_frame_unchanged_with(
        app,
        presented,
        config,
        crate::window::surface::PresentedSurface::default(),
        renderer_srgb,
        looped,
        animating,
        next_tick,
        crate::window::surface::QuietOrigin::Timer,
    )
}
