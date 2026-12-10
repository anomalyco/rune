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
        on_open_failed: None,
        on_close: None,
        on_rest: None,
        on_active_trim: None,
        on_quit: None,
        on_quit_cleanup: None,
        keep_visible_during_quit_cleanup: false,
        on_reopen: None,
        on_power: None,
        on_clipboard_change: None,
        on_open_args: None,
        on_spotlight_open: None, on_services: Default::default(),
        on_window_event: None,
        on_geometry: None,
        on_placement: None,
        on_edr: None,
        turn_scope: None,
        turn_scope_key: None,
        keep_layout: None,
        kept_layout: None,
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
    use wgpu::CurrentSurfaceTexture as S;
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
    use crate::frame::host_step::{self, Acquire, FrameHost, Gate, Outcome, RenderPrep, StepInfo};
    use crate::runtime::RuntimeCore;
    use crate::time::Instant;
    use crate::window::WakeEvent;
    use crate::window::host::app::{TypedWindowApp, WindowApp};
    use crate::window::host::draw::{MissState, apply_missed_core, quiet_frame_unchanged_with};
    use crate::window::host::events::{clear_quiet_on_expose, note_wake_pacing};
    use crate::window::surface::{
        Backoff, LoopFrame, Missed, Presented, PresentedSurface, QuietOrigin, Redraw, TimerFrame,
        resting_app_runtime_eligible,
    };
    use crate::{App, AppSpec, Color, Cx, El, Key, KeyEvent, LiveShape, Mods, Shape, Tx, col, el};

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

        fn animating(&self) -> bool {
            self.0.animating.load(Ordering::Relaxed)
        }

        fn draws_own(&self) -> bool {
            self.0.draws_own.load(Ordering::Relaxed)
        }
    }

    #[derive(Clone, Copy, Default)]
    enum PollAction {
        #[default]
        NoopDirty,
        ChangeVisual,
        StartCompAnimating,
        StartCompDrawsOwn,
        BumpPassiveRev,
    }

    struct WakeState {
        width: f32,
        polls: u32,
        views: Cell<u32>,
        action: PollAction,
        flags: CompFlags,
        passive_rev: Rc<Cell<u64>>,
        live_shape: Option<LiveShape>,
    }

    fn view(s: &WakeState, _: &mut Cx<WakeState>) -> El {
        s.views.set(s.views.get() + 1);
        let rev_c = Rc::clone(&s.passive_rev);
        let mut root = col()
            .key("root")
            .size(120.0, 60.0)
            .child(el().key("bar").size(s.width, 16.0).fill(Color::WHITE))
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
        root
    }

    fn poll(s: &mut WakeState, _: f64, _: &mut Tx) -> bool {
        s.polls += 1;
        match std::mem::replace(&mut s.action, PollAction::NoopDirty) {
            PollAction::NoopDirty => true,
            PollAction::ChangeVisual => {
                s.width += 4.0;
                true
            }
            PollAction::StartCompAnimating => {
                s.flags.animating.store(true, Ordering::Relaxed);
                true
            }
            PollAction::StartCompDrawsOwn => {
                s.flags.draws_own.store(true, Ordering::Relaxed);
                true
            }
            PollAction::BumpPassiveRev => {
                s.passive_rev.set(s.passive_rev.get() + 1);
                false
            }
        }
    }

    fn surface_config() -> wgpu::SurfaceConfiguration {
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            width: 120,
            height: 60,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        }
    }

    struct RestingAppHost {
        app: TypedWindowApp<WakeState>,
        clock: FrameClock,
        config: wgpu::SurfaceConfiguration,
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
        inject_miss: Option<Missed>,
        inject_live_after_step: Option<LiveShape>,
        inject_key_after_step: bool,
        quiet_gates: u32,
        draw_gates: u32,
        acquires: u32,
        presents: u32,
        unchanged_skips: u32,
        misses: u32,
    }

    impl RestingAppHost {
        fn new(now: Instant, flags: CompFlags, with_live: Option<LiveShape>) -> Self {
            let rev = Rc::new(Cell::new(1u64));
            let flags_c = flags.clone();
            let rev_c = Rc::clone(&rev);
            let live_c = with_live.clone();
            let spec = AppSpec::new(
                "Main",
                (120.0, 60.0),
                move || WakeState {
                    width: 24.0,
                    polls: 0,
                    views: Cell::new(0),
                    action: PollAction::NoopDirty,
                    flags: flags_c.clone(),
                    passive_rev: Rc::clone(&rev_c),
                    live_shape: live_c.clone(),
                },
                view,
            );
            let mut app = TypedWindowApp::from_app(
                App::new(spec).compositor(ToggleComp(flags)),
                Arc::new(|| {}),
            );
            app.rt.poll = Some(poll);
            app.rt.wall_start = Some(now);
            app.rt.set_live_visible(true);
            app.rt.set_live_waker(Arc::new(|| {}));
            assert!(!app.rt.frame(0.0));
            let config = surface_config();
            let surface = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
            let renderer_srgb = app.rt().srgb_blend();
            let mut presented = None;
            let idle = Presented::settle_surface(
                &mut presented,
                app.rt(),
                &config,
                surface,
                false,
                None,
                true,
                false,
            );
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
                inject_miss: None,
                inject_live_after_step: None,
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
            self.timer_frame.drawn();
            let origin = self.timer_frame.take_quiet_origin();
            let quiet_base = origin.is_some()
                && Presented::is_valid(&self.presented)
                && !self.app.compositor_animating()
                && !self.app.compositor_draws_own()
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
            if let Some(missed) = self.inject_miss.take() {
                return Acquire::Missed(missed);
            }
            Acquire::Ready(())
        }

        fn step_runtime(&mut self) -> StepInfo {
            let compositing = self.app.compositor_animating();
            let (core, mut driver) = self.app.rt.split_mut();
            let (animating, dt) = self.clock.advance_core(core, &mut driver, self.now, compositing);
            StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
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
            RenderPrep::Ready(())
        }

        fn render(&mut self, (): &mut (), _info: &StepInfo) -> bool {
            self.app.compositor_animating()
        }

        fn submit_and_present(&mut self, (): (), _info: &StepInfo) -> Instant {
            self.presents += 1;
            self.now
        }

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
    fn resting_app_wake_skips_unchanged_and_draws_on_change_new_swap_or_compositor_without_double_poll() {
        let now = crate::time::now();
        let flags = CompFlags::default();
        let mut host = RestingAppHost::new(now, flags.clone(), None);

        // 1. Resting producer-only app invalidation whose poll returns true without changing pixels:
        //    steps once, skips acquire/present.
        let polls0 = host.app.rt.state.polls;
        let views0 = host.app.rt.state.views.get();
        host.app.rt.state.action = PollAction::NoopDirty;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
        assert_eq!(host.quiet_gates, 1);
        assert_eq!(host.unchanged_skips, 1);
        assert_eq!(host.acquires, 0);
        assert_eq!(host.presents, 0);
        assert_eq!(host.app.rt.state.polls, polls0 + 1, "poll runs once");
        assert_eq!(host.app.rt.state.views.get(), views0 + 1, "view runs once");

        // 2. Host::drain app_wake() pre-poll path: poll runs in app_wake(), NOT a second time in step_quiet.
        host.app.rt.state.action = PollAction::NoopDirty;
        let woke = host.app.rt.with_scoped_driver(|core, app| core.app_wake(app));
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
        assert_eq!(host.acquires, 1);
        assert_eq!(host.presents, 1);
        assert_eq!(host.app.rt.state.polls, polls1 + 1, "must not re-poll on draw");
        assert_eq!(host.app.rt.state.views.get(), views1 + 1, "must not re-run view on draw");

        // 4. Same-sized new swap generation forces full Gate::Draw even with identical instances.
        host.surface.swap = 2;
        host.app.rt.state.action = PollAction::NoopDirty;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, 1, "new swap gen rejects quiet gate pre-step");
        assert_eq!(host.presents, 2);

        // 5. Compositor turning animating() ON during step_quiet forces draw (post-step recheck).
        host.app.rt.state.action = PollAction::StartCompAnimating;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.presents, 3);
        flags.animating.store(false, Ordering::Relaxed);
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert!(Presented::is_valid(&host.presented));
        assert_eq!(host.presents, 4);

        // 6. Compositor turning draws_own() ON during step_quiet forces draw (post-step recheck).
        host.app.rt.state.action = PollAction::StartCompDrawsOwn;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.presents, 5);
    }

    #[test]
    fn resting_app_wake_guard_input_live_slot_wait_os_expose_retry_and_passive_rev() {
        let now = crate::time::now();

        // A. TimerFrame::QuietApp transitions: slot wait, OS expose, mixed wake, coalesced wake.
        let mut timer = TimerFrame::default();
        let mut loops = LoopFrame::default();
        timer.asked_quiet_app();
        timer.drawn();
        assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App));
        assert_eq!(timer.take_quiet_origin(), None, "consumed once");

        // Mixed wake (resting app wake + due timer) fails closed while preserving timer stall.
        timer.asked_quiet_app();
        timer.asked_quiet(now);
        assert_eq!(timer.take_quiet_origin(), None, "mixed app+timer wake must draw in full");
        timer.drawn();
        assert!(timer.is_idle());

        // Coalesced resting app wake fails closed.
        timer.asked_quiet_app();
        timer.asked_quiet_app();
        assert_eq!(timer.take_quiet_origin(), None, "coalesced app wakes must fail closed");

        // OS expose (`Redraw::Idle` at paint entry) clears latched QuietApp; host-requested redraw keeps it.
        timer.asked_quiet_app();
        clear_quiet_on_expose(Redraw::Asked { at: now }, &mut timer);
        timer.drawn();
        assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App), "host-requested redraw preserves QuietApp");

        timer.asked_quiet_app();
        clear_quiet_on_expose(Redraw::Idle, &mut timer);
        timer.drawn();
        assert_eq!(timer.take_quiet_origin(), None, "OS expose must clear QuietApp");

        // WakeEvent::Live or Focus during slot wait clears QuietApp; FrameSlot defers until outcome.
        timer.asked_quiet_app();
        note_wake_pacing(&WakeEvent::Live(0), &mut timer, &mut loops);
        assert_eq!(timer.take_quiet_origin(), None, "WakeEvent::Live must clear QuietApp");

        timer.asked_quiet_app();
        timer.drawn();
        note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
        assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App), "FrameSlot defers clearing");

        #[cfg(target_os = "windows")]
        {
            use crate::window::slot::CameBack;

            for ok in [CameBack::Ready, CameBack::Stale] {
                timer.asked_quiet_app();
                timer.drawn();
                ok.apply_quiet_timer(&mut timer);
                assert_eq!(timer.take_quiet_origin(), Some(QuietOrigin::App), "{ok:?} preserves QuietApp");
            }
            for fail in [CameBack::TimedOut, CameBack::Probe, CameBack::Failed] {
                timer.asked_quiet_app();
                timer.drawn();
                fail.apply_quiet_timer(&mut timer);
                assert_eq!(timer.take_quiet_origin(), None, "{fail:?} clears QuietApp");
            }
        }

        // B. Live publication during speculative step forces draw and never loses wake.
        let live_shape = LiveShape::new(Shape::new().rect([0.0, 0.0, 12.0, 12.0], Color::WHITE));
        let mut live_host = RestingAppHost::new(now, CompFlags::default(), Some(live_shape.clone()));
        live_host.app.rt.state.action = PollAction::NoopDirty;
        live_host.inject_live_after_step = Some(live_shape);
        live_host.timer_frame.asked_quiet_app();
        live_host.advance();
        assert_eq!(host_step::run(&mut live_host), Outcome::Presented, "live update during step must draw");
        assert!(live_host.app.rt().live_pending(), "live_pending remains latched for next frame if published post-build");

        // C1. Input queued before gate forces Gate::Draw (never hijacks interactive frame).
        let mut host = RestingAppHost::new(now, CompFlags::default(), None);
        host.app.rt.update(|_, tx| tx.send_key(KeyEvent { key: Key::Tab, mods: Mods::default() }));
        host.timer_frame.asked_quiet_app();
        let draws0 = host.draw_gates;
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, draws0 + 1, "pre-existing queued input must take Gate::Draw");
        assert!(!host.app.rt().has_pending_input());
        assert!(Presented::is_valid(&host.presented));

        // C2. Input arriving during speculative step forces draw (never drops input).
        host.app.rt.state.action = PollAction::NoopDirty;
        host.inject_key_after_step = true;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented, "input arriving during step must draw");
        assert!(host.app.rt().has_pending_input(), "input remains queued for delivery on next turn");

        // Drain the queued key input so the host returns cleanly to rest.
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert!(!host.app.rt().has_pending_input());
        assert!(Presented::is_valid(&host.presented));

        // D. Acquire miss after speculative step invalidates Presented and does NOT duplicate poll.
        let polls_before_miss = host.app.rt.state.polls;
        host.app.rt.state.action = PollAction::ChangeVisual;
        host.inject_miss = Some(Missed::Timeout);
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Missed);
        assert_eq!(host.misses, 1);
        assert!(!Presented::is_valid(&host.presented), "acquire miss invalidates Presented");
        assert_eq!(host.app.rt.state.polls, polls_before_miss + 1, "miss after quiet step must not re-poll");
        // Retry draws cleanly through Gate::Draw without stale pixels.
        let draws_before_retry = host.draw_gates;
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, draws_before_retry + 1);
        assert!(Presented::is_valid(&host.presented));

        // E. Passive ShapeRev bumped BEFORE resting app wake: fails pre-step -> Gate::Draw -> paints rev 2 on first frame.
        let before_rev_bytes = bytemuck::cast_slice::<_, u8>(&host.app.rt.instances).to_vec();
        host.app.rt.state.passive_rev.set(2);
        let draws_before_pre = host.draw_gates;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.draw_gates, draws_before_pre + 1, "pre-existing dirty passive rev must take Gate::Draw");
        assert!(!host.app.rt().has_dirty_versioned_shape(), "passive rev 2 painted on first frame");
        assert_ne!(bytemuck::cast_slice::<_, u8>(&host.app.rt.instances), before_rev_bytes.as_slice());

        // F. Passive ShapeRev bumped DURING speculative step_quiet (in Hold mode): post-step check rejects skip,
        //    on_quiet_will_draw promotes rev 3 in Live mode without double-polling -> zero stale first frame!
        let rev2_bytes = bytemuck::cast_slice::<_, u8>(&host.app.rt.instances).to_vec();
        let polls_before_pas = host.app.rt.state.polls;
        let quiet_before_pas = host.quiet_gates;
        host.app.rt.state.action = PollAction::BumpPassiveRev;
        host.timer_frame.asked_quiet_app();
        host.advance();
        assert_eq!(host_step::run(&mut host), Outcome::Presented, "mid-step passive rev bump must draw");
        assert_eq!(host.quiet_gates, quiet_before_pas + 1, "entered quiet probe before poll bumped rev");
        assert_eq!(host.app.rt.state.polls, polls_before_pas + 1, "zero duplicated poll on passive rev promotion");
        assert!(!host.app.rt().has_dirty_versioned_shape(), "passive rev 3 promoted before acquire/present");
        assert_ne!(
            bytemuck::cast_slice::<_, u8>(&host.app.rt.instances),
            rev2_bytes.as_slice(),
            "first presented frame contains promoted passive rev 3 (no stale first frame)",
        );
    }
}