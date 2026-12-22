//! Per-attempt `FrameSkip` classification across `apply_missed_core`, `apply_lost_present_core`,
//! and `wgpu::CurrentSurfaceTexture` misses.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use super::{MissState, apply_missed_core};
use crate::app::Shared;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::{ObservationRegistration, ObservationSlot};
use crate::runtime::{Env, Runtime};
use crate::window::host::app::TypedWindowApp;
use crate::window::surface::{Backoff, Missed};
use crate::{FrameGate, FrameObservation, FrameOutcome, FrameSkip, el};

fn minimal_app(now: crate::time::Instant) -> TypedWindowApp<()> {
    let mut rt = Runtime::new((), |_, _| el().size(20.0, 20.0), (20.0, 20.0), Env::default());
    rt.wall_start = Some(now);
    rt.frame(0.0);
    TypedWindowApp {
        rt: rt.into(),
        shared: Arc::new(Shared::default()),
        shared_waker: Arc::new(|| {}),
        shared_defaults: None,
        comp: None,
        on_frame_drawn: None,
        on_close_request: None,
        on_quit_request: None,
        on_quit_key: None,
        on_open_failed: None,
        on_close: None,
        on_rest: None,
        on_memory_warning: None,
        on_active_trim: None,
        on_quit: None,
        on_quit_cleanup: None,
        keep_visible_during_quit_cleanup: false,
        on_reopen: None,
        on_power: None,
        on_clipboard_change: None,
        on_active_space: None,
        on_open_args: None,
        on_spotlight_open: None, on_share: None, on_services: Default::default(),
        on_window_event: None,
        on_geometry: None,
        on_placement: None,
        on_edr: None,
        turn_scope: None,
        turn_scope_key: None,
        keep_layout: None,
        kept_layout: None,
        remote_notifications: None,
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        dev_state: None,
    }
}

#[test]
fn apply_missed_core_reports_frame_skip_for_every_missed_variant() {
    let now = crate::time::now();
    let mut app = minimal_app(now);
    let clipboard = crate::clipboard::Client::default();
    let legacy = Rc::new(RefCell::new(Vec::<(FrameOutcome, Option<FrameSkip>)>::new()));
    let l_sink = legacy.clone();
    let obs = Rc::new(RefCell::new(Vec::<(FrameOutcome, Option<FrameSkip>)>::new()));
    let o_sink = obs.clone();
    let gate = FrameGate::new(true);
    let slot = ObservationSlot::new(ObservationRegistration {
        gate: gate.clone(),
        hook: Box::new(move |ev| {
            if let FrameObservation::Encoded(f) = ev {
                o_sink.borrow_mut().push((f.outcome(), f.skipped()));
            }
        }),
    });
    let mut reports = FrameReports::with_observability(
        Some(Box::new(move |f| l_sink.borrow_mut().push((f.outcome(), f.skipped())))),
        false,
        Some(slot),
        Some("main"),
    );
    let mut presented = None;
    let mut backoff = Backoff::default();
    let mut surface_ok = true;

    for missed in [Missed::Timeout, Missed::Occluded, Missed::Outdated, Missed::Unconfigured] {
        let saved = reports.begin_attempt(Some(gate.state()));
        let effects = apply_missed_core(
            MissState {
                app: &mut app,
                clipboard: &clipboard,
                reports: &mut reports,
                presented: &mut presented,
                backoff: &mut backoff,
                surface_ok: &mut surface_ok,
            },
            missed,
            true,
            true,
            now,
        );
        reports.end_attempt(saved);
        assert_eq!(effects.is_empty(), missed == Missed::Timeout, "{missed:?}");
    }
    assert!(!surface_ok, "Missed::Unconfigured clears surface_ok");

    let expected = vec![
        (FrameOutcome::Skipped, Some(FrameSkip::Timeout)),
        (FrameOutcome::Skipped, Some(FrameSkip::Covered)),
        (FrameOutcome::Skipped, Some(FrameSkip::Surface)),
        (FrameOutcome::Skipped, Some(FrameSkip::Surface)),
    ];
    assert_eq!(*legacy.borrow(), expected);
    assert_eq!(*obs.borrow(), expected);
}

#[test]
fn wgpu_current_surface_texture_misses_map_to_expected_frame_skip() {
    use rune_gpu::CurrentSurfaceTexture as S;
    let cases = [
        (S::Timeout, FrameSkip::Timeout),
        (S::Validation, FrameSkip::Timeout),
        (S::Occluded, FrameSkip::Covered),
        (S::Outdated, FrameSkip::Surface),
        (S::Lost, FrameSkip::Surface),
    ];
    for (status, expected) in cases {
        let missed = Missed::of(status).expect_err("expected miss");
        assert_eq!(crate::frame::encoded::skip_from_missed(missed), expected);
    }
}
mod resting_app_wake_tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use crate::compose::{Compositor, Frame};
    use crate::el::PassiveShapeMode;
    use crate::frame::clock::FrameClock;
    use crate::frame::host_step::{
        self, Acquire, FrameHost, Gate, Outcome, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
    };
    use crate::runtime::RuntimeCore;
    use crate::time::Instant;
    use crate::window::WakeEvent;
    use crate::window::host::app::{TypedWindowApp, WindowApp};
    use crate::window::host::draw::{
        MissState, allows_quiet_app_platform, apply_missed_core, latch_post_acquire_live_core,
        note_post_acquire_ready, quiet_frame_unchanged_with,
    };
    use crate::window::host::events::{clear_quiet_on_expose, note_wake_pacing};
    use crate::window::surface::{
        Backoff, LoopFrame, Missed, Presented, PresentedSurface, QuietOrigin, Redraw, TimerFrame,
        configure, resting_app_runtime_eligible,
    };
    use crate::{App, AppSpec, Color, Cx, El, Key, KeyEvent, LiveShape, Mods, Pixels, Shape, Tx, col, el};

    #[derive(Clone, Default)]
    struct CompFlags {
        animating: Arc<AtomicBool>,
        draws_own: Arc<AtomicBool>,
    }

    struct ToggleComp(CompFlags);

    impl Compositor<WakeState> for ToggleComp {
        fn render(&mut self, f: &mut Frame<'_, WakeState>) {
            f.draw_ui();
        }
        fn animating(&self) -> bool { self.0.animating.load(Ordering::Relaxed) }
        fn draws_own(&self) -> bool { self.0.draws_own.load(Ordering::Relaxed) }
    }

    #[derive(Clone, Copy, Default)]
    enum PollAction {
        #[default]
        NoopDirty,
        ChangeVisual,
        StartCompAnimating,
        StartCompDrawsOwn,
        SetCompositorMark(u32),
        BumpPassiveRev,
    }

    struct WakeState {
        width: f32,
        mark: u32,
        polls: u32,
        views: Cell<u32>,
        action: PollAction,
        flags: CompFlags,
        passive_rev: Rc<Cell<u64>>,
        live_shape: Option<LiveShape>,
        aspect_pixels: Option<Pixels>,
    }

    impl WakeState {
        fn initial() -> Self {
            Self {
                width: 24.0,
                mark: 0,
                polls: 0,
                views: Cell::new(0),
                action: PollAction::NoopDirty,
                flags: CompFlags::default(),
                passive_rev: Rc::new(Cell::new(1u64)),
                live_shape: None,
                aspect_pixels: None,
            }
        }
    }

    fn view(s: &WakeState, _: &mut Cx<WakeState>) -> El {
        s.views.set(s.views.get() + 1);
        let rev_c = Rc::clone(&s.passive_rev);
        let mut root = col()
            .key("root")
            .size(120.0, 60.0)
            .child(el().key("bar").size(s.width, 16.0).fill(Color::WHITE).mark(s.mark))
            .child(
                el().key("passive")
                    .size(40.0, 16.0)
                    .shape_with_rev(Rc::clone(&s.passive_rev), move |_, _, shape| {
                        let w = (rev_c.get() as f32 + 1.0) * 6.0;
                        shape.rect([0.0, 0.0, w, 12.0], Color::WHITE)
                    }),
            );
        if let Some(ls) = &s.live_shape {
            root = root.child(el().key("live").size(40.0, 16.0).live_shape(ls));
        }
        if let Some(px) = &s.aspect_pixels {
            root = root.child(el().key("aspect").absolute(60.0, 0.0).w(20.0).pixels(px));
        }
        root
    }

    fn poll(s: &mut WakeState, _: f64, _: &mut Tx) -> bool {
        s.polls += 1;
        match std::mem::replace(&mut s.action, PollAction::NoopDirty) {
            PollAction::NoopDirty => true,
            PollAction::ChangeVisual => { s.width += 4.0; true }
            PollAction::StartCompAnimating => { s.flags.animating.store(true, Ordering::Relaxed); true }
            PollAction::StartCompDrawsOwn => { s.flags.draws_own.store(true, Ordering::Relaxed); true }
            PollAction::SetCompositorMark(m) => { s.mark = m; true }
            PollAction::BumpPassiveRev => { s.passive_rev.set(s.passive_rev.get() + 1); false }
        }
    }

    fn surface_config() -> rune_gpu::SurfaceConfiguration {
        rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
            width: 120,
            height: 60,
            present_mode: rune_gpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        }
    }

    struct RestingAppHost {
        app: TypedWindowApp<WakeState>,
        clock: FrameClock,
        config: rune_gpu::SurfaceConfiguration,
        surface: PresentedSurface,
        presented: Option<Presented>,
        timer_frame: TimerFrame,
        backoff: Backoff,
        clipboard: crate::clipboard::Client,
        reports: crate::frame::encoded::FrameReports,
        surface_ok: bool,
        now: Instant,
        renderer_srgb: bool,
        quiet_origin: Option<QuietOrigin>,
        quiet_stepped: bool,
        post_acquire_live_checked: bool,
        post_acquire_latches: u32,
        frame_acquires: u32,
        inject_miss: Option<Missed>,
        inject_reacquire: Option<ReacquireReason>,
        inject_live_after_step: Option<LiveShape>,
        inject_live_during_acquire: Option<LiveShape>,
        inject_live_during_reacquire: Option<LiveShape>,
        inject_aspect_during_acquire: Option<(Pixels, u32, u32)>,
        inject_key_after_step: bool,
        quiet_gates: u32,
        draw_gates: u32,
        acquires: u32,
        presents: u32,
        unchanged_skips: u32,
        misses: u32,
    }

    impl RestingAppHost {
        fn new(now: Instant, flags: CompFlags, with_live: Option<LiveShape>, with_aspect: Option<Pixels>) -> Self {
            let spec = AppSpec::new("Main", (120.0, 60.0), WakeState::initial, view);
            let mut app = TypedWindowApp::from_app(
                App::new(spec).compositor(ToggleComp(flags.clone())),
                Arc::new(|| {}),
            );
            app.rt.state.flags = flags;
            app.rt.state.live_shape = with_live;
            app.rt.state.aspect_pixels = with_aspect;
            app.rt.track_marks = true;
            app.rt.poll = Some(poll);
            app.rt.wall_start = Some(now);
            app.rt.set_live_visible(true);
            app.rt.set_live_waker(Arc::new(|| {}));
            assert!(!app.rt.frame(0.0));
            for p in 0..app.rt.core().images.pages.len() { app.rt.core_mut().images.drain_page_uploads(p, false, |_, _, _, _, _| {}); }
            let config = surface_config();
            let surface = PresentedSurface { swap: configure::next_generation(), has_alpha: false, corners: 0.0 };
            let renderer_srgb = app.rt().srgb_blend();
            let mut presented = None;
            let idle = Presented::settle_surface(&mut presented, app.rt(), &config, surface, false, None, true, false);
            assert!(idle && Presented::is_valid(&presented));
            Self {
                app,
                clock: FrameClock::new(now),
                config,
                surface,
                presented,
                timer_frame: TimerFrame::default(),
                backoff: Backoff::default(),
                clipboard: crate::clipboard::Client::default(),
                reports: crate::frame::encoded::FrameReports::default(),
                surface_ok: true,
                now,
                renderer_srgb,
                quiet_origin: None,
                quiet_stepped: false,
                post_acquire_live_checked: false,
                post_acquire_latches: 0,
                frame_acquires: 0,
                inject_miss: None,
                inject_reacquire: None,
                inject_live_after_step: None,
                inject_live_during_acquire: None,
                inject_live_during_reacquire: None,
                inject_aspect_during_acquire: None,
                inject_key_after_step: false,
                quiet_gates: 0,
                draw_gates: 0,
                acquires: 0,
                presents: 0,
                unchanged_skips: 0,
                misses: 0,
            }
        }

        fn advance(&mut self) {
            self.now += Duration::from_millis(16);
        }
    }

    impl FrameHost for RestingAppHost {
        type Drawable = ();
        type Prepared = ();

        fn gate(&mut self) -> Gate {
            self.quiet_origin = None;
            self.quiet_stepped = false;
            self.post_acquire_live_checked = false;
            self.frame_acquires = 0;
            self.timer_frame.drawn();
            let origin = self.timer_frame.take_quiet_origin();
            let quiet_base = origin.is_some()
                && Presented::is_valid(&self.presented)
                && !self.app.compositor_animating()
                && !self.app.compositor_draws_own()
                && !self.app.rt().paint.has_compositor_markers()
                && self.renderer_srgb == self.app.rt().srgb_blend()
                && !self.app.rt().has_pending_frame_captures()
                && !self.app.rt().has_pending_subtree_captures()
                && !self.app.rt().has_pending_after_presented();
            let quiet = quiet_base
                && match origin {
                    Some(QuietOrigin::Timer) => true,
                    Some(QuietOrigin::App) => {
                        self.surface_ok
                            && self.surface.swap != 0
                            && self.presented.as_ref().is_some_and(|p| p.matches_surface(self.surface))
                            && resting_app_runtime_eligible(self.app.rt())
                    }
                    None => false,
                };
            if quiet {
                self.quiet_origin = origin;
                self.quiet_gates += 1;
                Gate::QuietTimer
            } else {
                self.draw_gates += 1;
                Gate::Draw
            }
        }

        fn step_quiet(&mut self) -> StepInfo {
            let (animating, dt) = RuntimeCore::with_passive_shape_mode_in(
                self,
                |h| h.app.rt_mut(),
                PassiveShapeMode::Hold,
                |h| {
                    let (core, mut driver) = h.app.rt.split_mut();
                    h.clock.advance_core(core, &mut driver, h.now, false)
                },
            );
            self.quiet_stepped = true;
            if let Some(ls) = self.inject_live_after_step.take() {
                assert!(ls.update(|sh| sh.rect([0.0, 0.0, 32.0, 12.0], Color::WHITE)));
            }
            if std::mem::take(&mut self.inject_key_after_step) {
                self.app.rt.update(|_, tx| tx.send_key(KeyEvent { key: Key::Tab, mods: Mods::default() }));
            }
            StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
        }

        fn is_unchanged(&mut self, info: &StepInfo) -> bool {
            if !self.surface_ok || self.surface.swap == 0 {
                return false;
            }
            let origin = self.quiet_origin.unwrap_or(QuietOrigin::Timer);
            quiet_frame_unchanged_with(
                &self.app,
                self.presented.as_ref(),
                &self.config,
                self.surface,
                self.renderer_srgb,
                false,
                info.animating,
                None,
                origin,
            )
        }

        fn on_unchanged(&mut self, _info: &StepInfo) {
            self.unchanged_skips += 1;
        }

        fn on_quiet_will_draw(&mut self) {
            if self.app.rt().has_dirty_versioned_shape() {
                let _ = self.app.rt_mut().repaint_dirty_versioned_shapes();
            }
        }

        fn acquire(&mut self) -> Acquire<()> {
            self.acquires += 1;
            self.frame_acquires += 1;
            if let Some(ls) = self.inject_live_during_acquire.take() {
                assert!(ls.update(|sh| sh.rect([0.0, 0.0, 36.0, 12.0], Color::WHITE)));
            } else if self.frame_acquires == 2 && let Some(ls) = self.inject_live_during_reacquire.take() {
                assert!(ls.update(|sh| sh.rect([0.0, 0.0, 28.0, 12.0], Color::WHITE)));
            }
            if let Some((px, w, h)) = self.inject_aspect_during_acquire.take() {
                px.set(w, h, [0u8, 255, 0, 255].repeat((w * h) as usize));
            }
            if let Some(missed) = self.inject_miss.take() {
                return Acquire::Missed(missed);
            }
            note_post_acquire_ready(&mut self.post_acquire_live_checked);
            Acquire::Ready(())
        }

        fn step_runtime(&mut self) -> StepInfo {
            let compositing = self.app.compositor_animating();
            let (core, mut driver) = self.app.rt.split_mut();
            let (animating, dt) = self.clock.advance_core(core, &mut driver, self.now, compositing);
            StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
        }

        fn post_step_check(&mut self, info: &mut StepInfo) -> PostStepCheck {
            if latch_post_acquire_live_core(self.quiet_stepped, &mut self.post_acquire_live_checked, &mut self.app, info) {
                self.post_acquire_latches += 1;
            }
            if let Some(reason) = self.inject_reacquire.take() { return PostStepCheck::Reacquire(reason); }
            PostStepCheck::Keep
        }

        fn on_missed(&mut self, missed: Missed, stepped: bool) {
            self.misses += 1;
            self.timer_frame.no_longer_quiet();
            self.timer_frame.drawn();
            let _ = apply_missed_core(
                MissState {
                    app: &mut self.app,
                    clipboard: &self.clipboard,
                    reports: &mut self.reports,
                    presented: &mut self.presented,
                    backoff: &mut self.backoff,
                    surface_ok: &mut self.surface_ok,
                },
                missed,
                false,
                stepped,
                self.now,
            );
        }

        fn prepare_render(&mut self, (): (), _info: &mut StepInfo) -> RenderPrep<()> {
            let rt = self.app.rt_mut();
            for p in 0..rt.images.pages.len() { rt.images.drain_page_uploads(p, false, |_, _, _, _, _| {}); }
            RenderPrep::Ready(())
        }
        fn render(&mut self, (): &mut (), _info: &StepInfo) -> bool { self.app.compositor_animating() }
        fn submit_and_present(&mut self, (): (), _info: &StepInfo) -> Instant { self.presents += 1; self.now }
        fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
            (Some(&mut self.clock), self.app.rt_mut())
        }

        fn settle(&mut self, _submitted: Instant, info: &StepInfo) {
            let rests = self.surface.swap != 0;
            let _ = Presented::settle_surface(
                &mut self.presented,
                self.app.rt(),
                &self.config,
                self.surface,
                info.animating,
                None,
                rests,
                self.app.compositor_draws_own(),
            );
        }
    }

    #[test]
    fn resting_app_wake_skips_unchanged_and_draws_on_change_new_swap_marks_or_compositor() {
        let now = crate::time::now();
        let flags = CompFlags::default();
        let mut host = RestingAppHost::new(now, flags.clone(), None, None);

        // 1. Resting producer-only app invalidation whose poll returns true without changing pixels:
        //    steps once, skips acquire/present.
        let polls0 = host.app.rt.state.polls;
        let views0 = host.app.rt.state.views.get();
        host.app.rt.state.action = PollAction::NoopDirty;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
        assert_eq!((host.quiet_gates, host.unchanged_skips, host.acquires, host.presents), (1, 1, 0, 0));
        assert_eq!((host.app.rt.state.polls, host.app.rt.state.views.get()), (polls0 + 1, views0 + 1));

        // 2. Host::drain app_wake() pre-poll path: poll runs in app_wake(), NOT a second time in step_quiet.
        host.app.rt.state.action = PollAction::NoopDirty;
        let woke = (&mut host.app as &mut dyn WindowApp).app_wake();
        assert_eq!(woke, Some(true));
        assert_eq!(host.app.rt.state.polls, polls0 + 2);
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
        assert_eq!(host.app.rt.state.polls, polls0 + 2, "must never double-poll after app_wake()");
        assert_eq!(host.acquires, 0);

        // 3. Real visual change during resting app wake: draws once with zero double poll/view.
        let polls1 = host.app.rt.state.polls;
        let views1 = host.app.rt.state.views.get();
        host.app.rt.state.action = PollAction::ChangeVisual;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!((host.acquires, host.presents), (1, 1));
        assert_eq!((host.app.rt.state.polls, host.app.rt.state.views.get()), (polls1 + 1, views1 + 1));

        // 4. Same-sized new monotonic swap generation forces full Gate::Draw even with identical instances.
        let next_swap = configure::next_generation();
        assert!(next_swap > host.surface.swap);
        host.surface.swap = next_swap;
        host.app.rt.state.action = PollAction::NoopDirty;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!((host.draw_gates, host.presents), (1, 2));

        // 5. Adding ONLY El::mark with draws_own()==false forces draw post-probe, and subsequent wake fails pre-probe.
        host.app.rt.state.action = PollAction::SetCompositorMark(7);
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented, "El::mark addition must draw");
        assert!(host.app.rt().paint.has_compositor_markers());
        assert_eq!(host.presents, 3);
        let draws_before_marked = host.draw_gates;
        host.app.rt.state.action = PollAction::SetCompositorMark(0);
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, draws_before_marked + 1, "marked resting frame must fail closed pre-probe");
        assert!(!host.app.rt().paint.has_compositor_markers());
        assert_eq!(host.presents, 4);

        // 6. Compositor turning animating() ON or draws_own() ON during step_quiet forces draw.
        host.app.rt.state.action = PollAction::StartCompAnimating;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.presents, 5);
        flags.animating.store(false, Ordering::Relaxed);
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert!(Presented::is_valid(&host.presented));
        assert_eq!(host.presents, 6);

        host.app.rt.state.action = PollAction::StartCompDrawsOwn;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.presents, 7);
    }

    #[test]
    fn resting_app_wake_guard_input_live_acquire_latch_x11_expose_retry_and_passive_rev() {
        let now = crate::time::now();

        // A. X11 fails closed (Expose coalesces into RedrawRequested); other platforms allow QuietOrigin::App.
        assert!(!allows_quiet_app_platform(true), "X11 must disallow QuietOrigin::App");
        assert!(allows_quiet_app_platform(false), "non-X11 platforms allow QuietOrigin::App");

        // B. TimerFrame::QuietApp transitions: slot wait, OS expose, mixed wake, coalesced wake.
        let mut timer = TimerFrame::default();
        let mut loops = LoopFrame::default();
        timer.asked_quiet_app();
        timer.drawn();
        assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App));
        assert_eq!(timer.take_quiet_origin(), None);

        timer.asked_quiet_app();
        timer.asked_quiet(now);
        assert_eq!(timer.take_quiet_origin(), None, "mixed app+timer wake must draw in full");
        timer.drawn();
        assert!(timer.is_idle());

        timer.asked_quiet_app();
        timer.asked_quiet_app();
        assert_eq!(timer.take_quiet_origin(), None, "coalesced app wakes must fail closed");

        timer.asked_quiet_app();
        clear_quiet_on_expose(Redraw::Asked { at: now }, &mut timer);
        timer.drawn();
        assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App));

        timer.asked_quiet_app();
        clear_quiet_on_expose(Redraw::Idle, &mut timer);
        timer.drawn();
        assert_eq!(timer.take_quiet_origin(), None, "OS expose must clear QuietApp");

        timer.asked_quiet_app();
        note_wake_pacing(&WakeEvent::Live(0), &mut timer, &mut loops);
        assert_eq!(timer.take_quiet_origin(), None, "WakeEvent::Live must clear QuietApp");

        timer.asked_quiet_app();
        timer.drawn();
        note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
        assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App));

        #[cfg(target_os = "windows")]
        {
            use crate::window::slot::CameBack;
            for ok in [CameBack::Ready, CameBack::Stale] {
                timer.asked_quiet_app();
                timer.drawn();
                ok.apply_quiet_timer(&mut timer);
                assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App));
            }
            for fail in [CameBack::TimedOut, CameBack::Probe, CameBack::Failed] {
                timer.asked_quiet_app();
                timer.drawn();
                fail.apply_quiet_timer(&mut timer);
                assert_eq!(timer.take_quiet_origin(), None);
            }
        }

        // C. Live publication arriving during step_quiet OR during acquire() is latched into THIS
        //    very first presented frame without double-polling (zero 1-frame latency penalty).
        let live_shape = LiveShape::new(Shape::new().rect([0.0, 0.0, 12.0, 12.0], Color::WHITE));
        let mut live_host = RestingAppHost::new(now, CompFlags::default(), Some(live_shape.clone()), None);
        let base_live_bytes = bytemuck::cast_slice::<_, u8>(&live_host.app.rt.instances).to_vec();
        let polls_l0 = live_host.app.rt.state.polls;
        live_host.app.rt.state.action = PollAction::NoopDirty;
        live_host.inject_live_after_step = Some(live_shape.clone());
        live_host.timer_frame.asked_quiet_app();
        live_host.advance();
        assert_eq!(host_step::run(&mut live_host), Outcome::Presented);
        assert_eq!(live_host.app.rt.state.polls, polls_l0 + 1, "post-acquire live latch must not double-poll");
        let after_step_live = bytemuck::cast_slice::<_, u8>(&live_host.app.rt.instances).to_vec();
        assert_ne!(after_step_live, base_live_bytes, "live publication during step landed in first presented frame");
        assert!(!live_host.app.rt().live_pending(), "latched live publication clears live_pending cleanly");

        // Live publication arriving DURING acquire() after quiet probe detected a visual change:
        let polls_l1 = live_host.app.rt.state.polls;
        live_host.app.rt.state.action = PollAction::ChangeVisual;
        live_host.inject_live_during_acquire = Some(live_shape.clone());
        live_host.timer_frame.asked_quiet_app();
        live_host.advance();
        assert_eq!(host_step::run(&mut live_host), Outcome::Presented);
        assert_eq!(live_host.app.rt.state.polls, polls_l1 + 1, "acquire-time live latch must not double-poll");
        assert!(!live_host.app.rt().live_pending(), "acquire-time live publication latched into this frame");
        let after_acquire_live = bytemuck::cast_slice::<_, u8>(&live_host.app.rt.instances).to_vec();
        assert_ne!(after_acquire_live, after_step_live);

        // Live publication arriving DURING a second acquire() wait after post-step Reacquire(Reblend):
        let polls_l2 = live_host.app.rt.state.polls;
        let latches_l2 = live_host.post_acquire_latches;
        live_host.app.rt.state.action = PollAction::ChangeVisual;
        live_host.inject_reacquire = Some(ReacquireReason::Reblend);
        live_host.inject_live_during_reacquire = Some(live_shape);
        live_host.timer_frame.asked_quiet_app();
        live_host.advance();
        assert_eq!(host_step::run(&mut live_host), Outcome::Presented);
        assert_eq!(live_host.frame_acquires, 2, "reblend must trigger second acquire");
        assert_eq!(live_host.post_acquire_latches, latches_l2 + 1, "second acquire must latch new live update");
        assert_eq!(live_host.app.rt.state.polls, polls_l2 + 1, "reacquire live latch must not double-poll");
        assert!(!live_host.app.rt().live_pending(), "reacquire-time live update latched into this frame");
        assert_ne!(bytemuck::cast_slice::<_, u8>(&live_host.app.rt.instances), after_acquire_live.as_slice());

        // D. Input queued before gate takes Gate::Draw; input arriving during step_quiet forces draw.
        let mut host = RestingAppHost::new(now, CompFlags::default(), None, None);
        host.app.rt.update(|_, tx| tx.send_key(KeyEvent { key: Key::Tab, mods: Mods::default() }));
        host.timer_frame.asked_quiet_app();
        let draws0 = host.draw_gates;
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, draws0 + 1);
        assert!(!host.app.rt().has_pending_input() && Presented::is_valid(&host.presented));

        host.app.rt.state.action = PollAction::NoopDirty;
        host.inject_key_after_step = true;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert!(host.app.rt().has_pending_input());
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert!(!host.app.rt().has_pending_input() && Presented::is_valid(&host.presented));

        // E. Acquire miss after quiet step invalidates Presented and does NOT duplicate poll.
        let polls_before_miss = host.app.rt.state.polls;
        host.app.rt.state.action = PollAction::ChangeVisual;
        host.inject_miss = Some(Missed::Timeout);
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Missed);
        assert!(!Presented::is_valid(&host.presented));
        assert_eq!(host.app.rt.state.polls, polls_before_miss + 1);
        let draws_before_retry = host.draw_gates;
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, draws_before_retry + 1);
        assert!(Presented::is_valid(&host.presented));

        // F. Passive ShapeRev bumped pre-step -> Gate::Draw; bumped mid-step -> promoted in on_quiet_will_draw.
        let before_rev_bytes = bytemuck::cast_slice::<_, u8>(&host.app.rt.instances).to_vec();
        host.app.rt.state.passive_rev.set(2);
        let draws_before_pre = host.draw_gates;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, draws_before_pre + 1);
        assert!(!host.app.rt().has_dirty_versioned_shape());
        assert_ne!(bytemuck::cast_slice::<_, u8>(&host.app.rt.instances), before_rev_bytes.as_slice());

        let rev2_bytes = bytemuck::cast_slice::<_, u8>(&host.app.rt.instances).to_vec();
        let polls_before_pas = host.app.rt.state.polls;
        let quiet_before_pas = host.quiet_gates;
        host.app.rt.state.action = PollAction::BumpPassiveRev;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!((host.quiet_gates, host.app.rt.state.polls), (quiet_before_pas + 1, polls_before_pas + 1));
        assert!(!host.app.rt().has_dirty_versioned_shape());
        assert_ne!(bytemuck::cast_slice::<_, u8>(&host.app.rt.instances), rev2_bytes.as_slice());
    }

    #[test]
    fn post_acquire_live_latch_reconciles_resized_pixel_aspect_before_present() {
        let now = crate::time::now();
        let aspect_px = Pixels::from_rgba(8, 8, [255u8, 0, 0, 255].repeat(8 * 8));
        let mut host = RestingAppHost::new(now, CompFlags::default(), None, Some(aspect_px.clone()));
        let rect_of = |h: &RestingAppHost| {
            h.app.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("aspect")).unwrap().rect
        };
        assert_eq!((rect_of(&host)[2], rect_of(&host)[3]), (20.0, 20.0));

        let polls0 = host.app.rt.state.polls;
        host.app.rt.state.action = PollAction::ChangeVisual;
        host.inject_aspect_during_acquire = Some((aspect_px, 16, 8));
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.quiet_gates, 1);
        assert_eq!(host.app.rt.state.polls, polls0 + 1, "aspect relayout must not double-poll");
        assert!(!host.app.rt().live_pending(), "pixel aspect wake consumed after reconciliation");
        assert_eq!((rect_of(&host)[2], rect_of(&host)[3]), (20.0, 10.0), "resized image must relayout before first present");
    }
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn pose_frame_gate_prepolls_nonmutating_timer_and_app_wake_and_falls_back_on_mutation() {
    use std::time::Duration;

    use crate::present::{
        PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
    };
    use crate::window::WakeGate;
    use crate::window::host::app::WindowApp;
    use crate::window::surface::{FrameDecision, LoopGate, TouchKind};
    use crate::{App, AppSpec, Color, Cx, El, GesturePhase, ScrollSpec, Tx, WheelEvent, col};

    struct PrepollState {
        polls: u32,
        mutate_next: bool,
        immediate_wake_next: bool,
        tick: u32,
    }

    fn prepoll_view(s: &PrepollState, _: &mut Cx<PrepollState>) -> El {
        let rows = (0..32usize).map(|i| {
            el().key(format!("r-{i}")).size(180.0, 28.0).fill(if (i + s.tick as usize) % 2 == 0 {
                Color { r: 0.16, g: 0.21, b: 0.29, a: 1.0 }
            } else {
                Color { r: 0.20, g: 0.27, b: 0.36, a: 1.0 }
            })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(88))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 960.0), 0.0));
        el().w_full().h_full().fill(Color { r: 0.07, g: 0.09, b: 0.12, a: 1.0 }).child(
            col()
                .key("scroll-list")
                .absolute(10.0, 10.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec::default())
                .children(rows)
                .retained_layer(spec),
        )
    }

    fn prepoll_fn(s: &mut PrepollState, _: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        if s.immediate_wake_next {
            s.immediate_wake_next = false;
            tx.wake_after(Duration::ZERO);
            return false;
        }
        tx.wake_after(Duration::from_millis(50));
        if s.mutate_next {
            s.mutate_next = false;
            s.tick += 1;
            true
        } else {
            false
        }
    }

    let spec = AppSpec::new(
        "PosePrepoll",
        (240.0, 190.0),
        || PrepollState { polls: 0, mutate_next: false, immediate_wake_next: false, tick: 0 },
        prepoll_view,
    );
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    app.rt.set_system_reduced_motion(false);
    app.rt.poll = Some(prepoll_fn);
    let _ = app.rt.frame(0.0);
    for _ in 0..8 {
        if !app.rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let _ = app
        .rt
        .present_arm_pose_headless([240, 190])
        .expect("retained scrollport must arm PoseOnly");

    // 1. Due non-mutating `poll_wake_deadline()` pre-polls and stays on `FrameDecision::PoseOnly`
    //    with zero disarm and zero `UnrelatedDirtyOrCommit` rejection.
    app.rt.core_mut().clock += 0.06;
    app.rt.wheel_event(
        WheelEvent::new(0.0, -24.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert_eq!(
        app.rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "raw preflight must see due poll deadline before host pre-poll"
    );
    let polls_before = app.rt.state.polls;
    let rej_before = app
        .rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit);
    let app_woken = WakeGate::new();
    let res = super::quiet::resolve_pose_frame_decision(
        &mut app,
        &app_woken,
        LoopGate::default(),
        TouchKind::WheelOnly,
        false,
        true,
        false,
    );
    assert!(res.pre_polled);
    assert_eq!(res.decision, FrameDecision::PoseOnly);
    assert_eq!(res.runtime_pose, Ok(()));
    assert_eq!(app.rt.state.polls, polls_before + 1);
    assert!(app.rt().paint.present.as_deref().unwrap().armed_pose_layer().is_some());
    assert_eq!(
        app.rt
            .present_pose_telemetry()
            .rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit),
        rej_before
    );

    // 2. Pure `app_wake_pending` (zero Shared updates) on `WheelOnly` pre-polls and stays `PoseOnly`.
    let waker = app_woken.waker(|| true);
    waker();
    assert!(app_woken.is_pending());
    let res_wake = super::quiet::resolve_pose_frame_decision(
        &mut app,
        &app_woken,
        LoopGate { app_wake_pending: true, ..LoopGate::default() },
        TouchKind::WheelOnly,
        false,
        true,
        false,
    );
    assert!(res_wake.pre_polled);
    assert!(!res_wake.app_wake_pending);
    assert!(!app_woken.is_pending());
    assert_eq!(res_wake.decision, FrameDecision::PoseOnly);

    // 2b. `TouchKind::Other` (e.g. a completed click / host event with no pending commit or button
    //     held) MUST fail closed to `FrameDecision::Full` and never bypass redraw into `PoseOnly`.
    app.rt.pointer_move(100.0, 101.0);
    let res_other = super::quiet::resolve_pose_frame_decision(
        &mut app,
        &app_woken,
        LoopGate::default(),
        TouchKind::Other,
        false,
        true,
        false,
    );
    assert!(!res_other.pre_polled);
    assert_eq!(res_other.decision, FrameDecision::Full);

    // 3. A due mutating poll cleanly falls back to `FrameDecision::Full` and arms `TimerWake::Asked`
    //    so the ensuing `Full` frame does not double-poll.
    app.rt.state.mutate_next = true;
    app.rt.core_mut().clock += 0.06;
    let polls_before_mut = app.rt.state.polls;
    let res_mut = super::quiet::resolve_pose_frame_decision(
        &mut app,
        &app_woken,
        LoopGate::default(),
        TouchKind::WheelOnly,
        false,
        true,
        false,
    );
    assert!(res_mut.pre_polled);
    assert_eq!(res_mut.decision, FrameDecision::Full);
    assert_eq!(res_mut.runtime_pose, Err(PoseRejectReason::UnrelatedDirtyOrCommit));
    assert_eq!(app.rt.state.polls, polls_before_mut + 1);
    let _ = app.rt.frame(1.0 / 60.0);
    assert_eq!(
        app.rt.state.polls,
        polls_before_mut + 1,
        "Full fallback after mutating pre-poll must not double-poll"
    );

    // 4. Timer-only pre-poll requesting `wake_after(Duration::ZERO)` (`needs_full == true` even
    //    when returning `false` with `app_wake_pending == false`) MUST force `FrameDecision::Full`.
    let _ = app.rt.present_arm_pose_headless([240, 190]).expect("re-arm PoseOnly");
    app.rt.core_mut().clock += 0.06;
    app.rt.wheel_event(
        WheelEvent::new(0.0, -16.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true),
    );
    app.rt.state.immediate_wake_next = true;
    let res_zero = super::quiet::resolve_pose_frame_decision(
        &mut app,
        &app_woken,
        LoopGate::default(),
        TouchKind::WheelOnly,
        false,
        true,
        false,
    );
    assert!(res_zero.pre_polled);
    assert_eq!(res_zero.decision, FrameDecision::Full);
    assert_eq!(res_zero.runtime_pose, Err(PoseRejectReason::UnrelatedDirtyOrCommit));
    app.rt.present_shutdown();
}
