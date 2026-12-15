//! Tests that `WindowFrame::is_unchanged` (`quiet_frame_unchanged`) rechecks post-step
//! compositor animation and custom drawing so a quiet timer turn draws whenever the step turns
//! the compositor on while leaving the UI instances unchanged.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::quiet_frame_unchanged;
use crate::compose::{Compositor, Frame};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, Outcome, RenderPrep, StepInfo};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::window::surface::Presented;
use crate::{App, AppSpec, Cx, El, Tx, el};

#[derive(Clone, Default)]
struct CompFlags {
    animating: Arc<AtomicBool>,
    draws_own: Arc<AtomicBool>,
}

struct ToggleComp(CompFlags);

impl Compositor<State> for ToggleComp {
    fn render(&mut self, f: &mut Frame<'_, State>) {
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
enum TurnAction {
    #[default]
    None,
    StartAnimating,
    StartDrawsOwn,
}

#[derive(Default)]
struct State {
    next: TurnAction,
    flags: CompFlags,
    polls: u32,
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    el().size(40.0, 20.0)
}

fn poll(s: &mut State, _: f64, _: &mut Tx) -> bool {
    s.polls += 1;
    match std::mem::replace(&mut s.next, TurnAction::None) {
        TurnAction::None => {}
        TurnAction::StartAnimating => s.flags.animating.store(true, Ordering::Relaxed),
        TurnAction::StartDrawsOwn => s.flags.draws_own.store(true, Ordering::Relaxed),
    }
    false
}

fn surface_config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 40,
        height: 20,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

struct QuietCompositorHost {
    app: TypedWindowApp<State>,
    clock: FrameClock,
    config: rune_gpu::SurfaceConfiguration,
    presented: Option<Presented>,
    now: Instant,
    renderer_srgb: bool,
    quiet_gates: u32,
    acquires: u32,
    presents: u32,
    unchanged_skips: u32,
}

impl QuietCompositorHost {
    fn new(now: Instant, flags: CompFlags) -> Self {
        let spec = AppSpec::new("Main", (40.0, 20.0), State::default, view);
        let mut app = TypedWindowApp::from_app(
            App::new(spec).compositor(ToggleComp(flags.clone())),
            Arc::new(|| {}),
        );
        app.rt.state.flags = flags;
        app.rt.poll = Some(poll);
        app.rt.wall_start = Some(now);
        assert!(!app.rt.frame(0.0));
        let config = surface_config();
        let renderer_srgb = app.rt().srgb_blend();
        let mut presented = None;
        let idle = Presented::settle_core(&mut presented, app.rt(), &config, false, None, true, false);
        assert!(idle && Presented::is_valid(&presented), "resting frame must settle valid Presented");
        Self {
            app,
            clock: FrameClock::new(now),
            config,
            presented,
            now,
            renderer_srgb,
            quiet_gates: 0,
            acquires: 0,
            presents: 0,
            unchanged_skips: 0,
        }
    }

    fn advance(&mut self) {
        self.now += Duration::from_millis(16);
    }
}

impl FrameHost for QuietCompositorHost {
    type Drawable = ();
    type Prepared = ();

    fn gate(&mut self) -> Gate {
        if Presented::is_valid(&self.presented)
            && !self.app.compositor_animating()
            && !self.app.compositor_draws_own()
            && self.renderer_srgb == self.app.rt().srgb_blend()
        {
            self.quiet_gates += 1;
            Gate::QuietTimer
        } else {
            Gate::Draw
        }
    }

    fn step_quiet(&mut self) -> StepInfo {
        let (core, mut driver) = self.app.rt.split_mut();
        let (animating, dt) = self.clock.advance_core(core, &mut driver, self.now, false);
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
    }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        quiet_frame_unchanged(
            &self.app,
            self.presented.as_ref(),
            &self.config,
            self.renderer_srgb,
            false,
            info.animating,
            None,
        )
    }

    fn on_unchanged(&mut self, _info: &StepInfo) {
        self.unchanged_skips += 1;
    }

    fn acquire(&mut self) -> Acquire<()> {
        self.acquires += 1;
        Acquire::Ready(())
    }

    fn step_runtime(&mut self) -> StepInfo {
        let compositing = self.app.compositor_animating();
        let (core, mut driver) = self.app.rt.split_mut();
        let (animating, dt) = self.clock.advance_core(core, &mut driver, self.now, compositing);
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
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
        let _ = Presented::settle_core(
            &mut self.presented,
            self.app.rt(),
            &self.config,
            info.animating,
            None,
            true,
            self.app.compositor_draws_own(),
        );
    }
}

#[test]
fn quiet_timer_draws_when_compositor_starts_animating_or_drawing_during_step() {
    let now = crate::time::now();
    let flags = CompFlags::default();
    let mut host = QuietCompositorHost::new(now, flags.clone());
    let initial_polls = host.app.rt.state.polls;

    // 1. Resting quiet timer with idle compositor and unchanged UI skips acquire/present.
    host.advance();
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    assert_eq!(host.app.rt.state.polls, initial_polls + 1);
    assert_eq!(host.quiet_gates, 1);
    assert_eq!(host.unchanged_skips, 1);
    assert_eq!(host.acquires, 0);
    assert_eq!(host.presents, 0);

    // 2. Quiet timer step turns compositor `animating()` ON with zero UI change: must draw.
    host.app.rt.state.next = TurnAction::StartAnimating;
    host.advance();
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.app.rt.state.polls, initial_polls + 2);
    assert_eq!(host.quiet_gates, 2, "turn entered Gate::QuietTimer before compositor started");
    assert_eq!(host.unchanged_skips, 1, "post-step compositor animation must prevent quiet skip");
    assert_eq!(host.acquires, 1);
    assert_eq!(host.presents, 1);

    // Stop compositor animation, re-settle resting Presented, and verify quiet skips resume.
    flags.animating.store(false, Ordering::Relaxed);
    host.advance();
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(Presented::is_valid(&host.presented));
    assert_eq!(host.presents, 2);

    host.advance();
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    assert_eq!(host.quiet_gates, 3);
    assert_eq!(host.unchanged_skips, 2);
    assert_eq!(host.presents, 2);

    // 3. Quiet timer step turns compositor `draws_own()` ON with zero UI change: must draw.
    host.app.rt.state.next = TurnAction::StartDrawsOwn;
    host.advance();
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.quiet_gates, 4, "turn entered Gate::QuietTimer before draws_own turned on");
    assert_eq!(host.unchanged_skips, 2, "post-step compositor draws_own must prevent quiet skip");
    assert_eq!(host.acquires, 3);
    assert_eq!(host.presents, 3);

    // Clear draws_own, re-settle a non-composed frame, and verify one-shot compositor redraw
    // requests also reject quiet skip.
    flags.draws_own.store(false, Ordering::Relaxed);
    host.advance();
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.presents, 4);

    host.app.rt_mut().frame.request_compositor_redraw();
    assert!(host.app.compositor_animating());
    assert!(
        !quiet_frame_unchanged(
            &host.app,
            host.presented.as_ref(),
            &host.config,
            host.renderer_srgb,
            false,
            false,
            None,
        ),
        "one-shot compositor redraw request must prevent quiet skip",
    );
    assert!(host.app.rt_mut().frame.take_compositor_redraw());

    host.advance();
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    assert_eq!(host.unchanged_skips, 3);
    assert_eq!(host.presents, 4);
}
