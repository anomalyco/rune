use super::{OpacitySeam, apply_opacity_with};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Call {
    Hittest(bool),
    Alpha(f32, bool),
}

#[derive(Default)]
struct FakeSeam {
    calls: Vec<Call>,
}

impl OpacitySeam for FakeSeam {
    fn set_cursor_hittest(&mut self, hittest: bool) {
        self.calls.push(Call::Hittest(hittest));
    }

    fn set_native_alpha(&mut self, alpha: f32, keep_layered: bool) {
        self.calls.push(Call::Alpha(alpha, keep_layered));
    }
}

#[test]
fn partial_fades_never_churn_cursor_hittest_until_crossing_zero() {
    let mut zero = false;
    let mut seam = FakeSeam::default();

    apply_opacity_with(0.8, false, false, true, &mut zero, &mut seam);
    apply_opacity_with(0.4, false, false, true, &mut zero, &mut seam);
    apply_opacity_with(0.01, false, false, true, &mut zero, &mut seam);
    assert!(!zero);
    assert_eq!(
        seam.calls,
        vec![Call::Alpha(0.8, false), Call::Alpha(0.4, false), Call::Alpha(0.01, false)],
    );

    seam.calls.clear();
    apply_opacity_with(0.0, false, false, true, &mut zero, &mut seam);
    assert!(zero);
    assert_eq!(seam.calls, vec![Call::Hittest(false), Call::Alpha(0.0, true)]);

    seam.calls.clear();
    apply_opacity_with(0.02, false, false, true, &mut zero, &mut seam);
    assert!(!zero);
    assert_eq!(seam.calls, vec![Call::Hittest(true), Call::Alpha(0.02, false)]);
}

#[test]
fn click_through_and_concealed_override_hittest_and_suppress_visual_when_disallowed() {
    let mut zero = false;
    let mut seam = FakeSeam::default();

    // Crossing 0 -> >0 while `click_through = true` keeps hit-testing disabled.
    apply_opacity_with(0.0, true, false, true, &mut zero, &mut seam);
    apply_opacity_with(0.5, true, false, true, &mut zero, &mut seam);
    assert_eq!(
        seam.calls,
        vec![
            Call::Hittest(false),
            Call::Alpha(0.0, true),
            Call::Hittest(false),
            Call::Alpha(0.5, true),
        ],
    );

    // While concealed on macOS (`allow_visual = false`), visual alpha is not touched.
    seam.calls.clear();
    apply_opacity_with(0.0, false, true, false, &mut zero, &mut seam);
    apply_opacity_with(0.4, false, true, false, &mut zero, &mut seam);
    assert_eq!(seam.calls, vec![Call::Hittest(false), Call::Hittest(false)]);
}

fn sample_surface_config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 200,
        height: 120,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 1,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

fn sample_surface() -> crate::window::surface::PresentedSurface {
    crate::window::surface::PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 }
}

fn sample_runtime(start: crate::time::Instant) -> crate::Runtime<u32> {
    fn view(n: &u32, _: &mut crate::Cx<u32>) -> crate::El {
        crate::el()
            .key("root")
            .size(*n as f32 + 24.0, 24.0)
            .fill(if *n == 0 { crate::Color::WHITE } else { crate::Color::BLACK })
    }
    let mut rt = crate::Runtime::new(0u32, view, (200.0, 120.0), crate::Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_live_visible(true);
    rt.core_mut().wall_start = Some(start);
    rt
}

struct FakeOpacityHost {
    rt: crate::Runtime<u32>,
    clock: crate::frame::clock::FrameClock,
    cfg: rune_gpu::SurfaceConfiguration,
    presented: Option<crate::window::surface::Presented>,
    frame_move: Option<super::super::stepping::FrameMove>,
    opacity: crate::window::opacity::WindowOpacity,
    zero_hittest: bool,
    seam: FakeSeam,
    start: crate::time::Instant,
    at: crate::time::Instant,
    idle: bool,
    first_frame: bool,
    live_resize: bool,
    hidden: bool,
    from_display_tick: bool,
    acquires: u32,
    presents: u32,
    opacity_steps: u32,
    quiet_will_draw: u32,
    last_pacing: Option<super::super::draw::quiet::UnchangedPacing>,
    mutate_in_quiet: bool,
    pre_poll_pair: bool,
    live_resize_surface_matches: bool,
    post_step_opacity: Option<crate::window::opacity::OpacityRequest>,
    post_step_frame: Option<crate::window::frame::FrameRequest>,
}

impl FakeOpacityHost {
    fn new(start: crate::time::Instant) -> Self {
        Self {
            rt: sample_runtime(start),
            clock: crate::frame::clock::FrameClock::new(start),
            cfg: sample_surface_config(),
            presented: None,
            frame_move: None,
            opacity: crate::window::opacity::WindowOpacity::new(),
            zero_hittest: false,
            seam: FakeSeam::default(),
            start,
            at: start,
            idle: true,
            first_frame: true,
            live_resize: false,
            hidden: false,
            from_display_tick: false,
            acquires: 0,
            presents: 0,
            opacity_steps: 0,
            quiet_will_draw: 0,
            last_pacing: None,
            mutate_in_quiet: false,
            pre_poll_pair: false,
            live_resize_surface_matches: true,
            post_step_opacity: None,
            post_step_frame: None,
        }
    }

    fn secs(&self, at: crate::time::Instant) -> f64 {
        at.saturating_duration_since(self.start).as_secs_f64()
    }

    fn flush_opacity(&mut self) {
        apply_opacity_with(
            self.opacity.current(),
            false,
            false,
            true,
            &mut self.zero_hittest,
            &mut self.seam,
        );
    }

    fn run_at(&mut self, secs: f64) -> crate::frame::host_step::Outcome {
        self.at = self.start + std::time::Duration::from_secs_f64(secs);
        crate::frame::host_step::run(self)
    }
}

impl crate::frame::host_step::FrameHost for FakeOpacityHost {
    type Drawable = u32;
    type Prepared = u32;

    fn gate(&mut self) -> crate::frame::host_step::Gate {
        use crate::frame::host_step::Gate;
        use crate::window::surface::{FrameDecision, LoopGate, PoseGate, Presented, TouchKind, decide_frame_path};
        let window_frame_pending = super::frame_move_pending_core(self.rt.core());
        let frame_moving = super::frame_move_moving_core(&self.frame_move);
        let loop_gate = LoopGate {
            untouched: true,
            hidden: self.hidden,
            live_resize: self.live_resize,
            window_frame_pending,
            frame_moving,
            ..LoopGate::default()
        };
        let decision = decide_frame_path(loop_gate, PoseGate { touch: TouchKind::Untouched, ..PoseGate::default() });
        if std::mem::take(&mut self.pre_poll_pair) {
            self.rt.core_mut().host.window_frame = Some(crate::window::frame::FrameRequest {
                size: Some((320.0, 220.0)),
                ..Default::default()
            });
            self.rt.core_mut().host.window_opacity = Some(crate::window::opacity::OpacityRequest::new(
                0.3,
                Some(rune_motion::Spring::new(0.2, 0.0)),
            ));
        }
        let (window_frame_pending, frame_moving) = (
            super::frame_move_pending_core(self.rt.core()),
            super::frame_move_moving_core(&self.frame_move),
        );
        let opacity_active = self.opacity.is_animating()
            || super::opacity_pending_core(self.rt.core(), &self.opacity);
        let host_ready = !self.hidden
            && (!self.live_resize || self.live_resize_surface_matches)
            && Presented::has_shown(&self.presented)
            && !window_frame_pending
            && !frame_moving
            && super::super::draw::quiet::quiet_tick_wake_admitted(
                self.from_display_tick, false, false, opacity_active, false, true, false,
            );
        let quiet = decision != FrameDecision::PoseOnly
            && super::super::draw::quiet::quiet_tick_eligible(
                self.rt.core(), decision, host_ready, self.rt.core().srgb_blend(),
            );
        if quiet { Gate::QuietTimer } else { Gate::Draw }
    }

    fn before_acquire(&mut self) {
        if !self.hidden && !self.live_resize {
            let now = self.secs(self.at);
            self.opacity_steps += 1;
            if super::step_opacity_core(self.rt.core_mut(), &mut self.opacity, now, true) {
                self.flush_opacity();
            }
        }
    }

    fn step_quiet(&mut self) -> crate::frame::host_step::StepInfo {
        self.rt.core_mut().host.window_resting = !self.live_resize
            && !super::frame_move_moving_core(&self.frame_move)
            && !super::frame_move_pending_core(self.rt.core());
        if !self.hidden && !self.live_resize {
            let now = self.secs(self.at);
            self.opacity_steps += 1;
            if super::step_opacity_core(self.rt.core_mut(), &mut self.opacity, now, true) {
                self.flush_opacity();
            }
        }
        if std::mem::take(&mut self.mutate_in_quiet) {
            self.rt.update(|n, tx| { *n += 1; tx.instant(); });
        }
        let (core, mut app) = self.rt.split_mut();
        let (animating, dt) = self.clock.advance_core(core, &mut app, self.at, false);
        if let Some(req) = self.post_step_frame.take() {
            self.rt.core_mut().host.window_frame = Some(req);
        }
        if let Some(req) = self.post_step_opacity.take() {
            self.rt.core_mut().host.window_opacity = Some(req);
        }
        if !self.hidden && !self.live_resize {
            let now = self.secs(self.at);
            if super::latch_post_frame_opacity_core(self.rt.core_mut(), &mut self.opacity, now, true) {
                self.flush_opacity();
            }
        }
        crate::frame::host_step::StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms: 0.0,
            presents_at: Some(self.at),
        }
    }

    fn is_unchanged(&mut self, _info: &crate::frame::host_step::StepInfo) -> bool {
        self.presented
            .as_ref()
            .is_some_and(|p| p.unchanged_tick_surface(self.rt.core(), &self.cfg, sample_surface()))
    }

    fn on_unchanged(&mut self, info: &crate::frame::host_step::StepInfo) {
        let moving = super::window_motion_keeps_pacing(
            self.hidden,
            super::motion_moving(&self.frame_move, &self.opacity),
            super::opacity_pending_core(self.rt.core(), &self.opacity),
        );
        let (action, _) = super::super::draw::quiet::settle_unchanged_core(
            &mut self.presented,
            &mut self.idle,
            self.rt.core(),
            info.animating,
            moving,
            None,
            false,
            false,
            self.hidden,
            false,
            1,
            true,
            false,
            true,
        );
        self.last_pacing = Some(action);
    }

    fn on_quiet_will_draw(&mut self) {
        self.quiet_will_draw += 1;
    }

    fn acquire(&mut self) -> crate::frame::host_step::Acquire<u32> {
        self.acquires += 1;
        crate::frame::host_step::Acquire::Ready(self.acquires)
    }

    fn step_runtime(&mut self) -> crate::frame::host_step::StepInfo {
        self.rt.core_mut().host.window_resting = !self.live_resize
            && !super::frame_move_moving_core(&self.frame_move)
            && !super::frame_move_pending_core(self.rt.core());
        let first = std::mem::replace(&mut self.first_frame, false);
        let (core, mut app) = self.rt.split_mut();
        let (animating, dt) = if first {
            self.clock.hold(self.at);
            (core.frame(&mut app, 0.0), 0.0)
        } else {
            self.clock.advance_core(core, &mut app, self.at, false)
        };
        crate::frame::host_step::StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms: 0.0,
            presents_at: Some(self.at),
        }
    }

    fn prepare_render(
        &mut self,
        drawable: u32,
        _info: &mut crate::frame::host_step::StepInfo,
    ) -> crate::frame::host_step::RenderPrep<u32> {
        crate::frame::host_step::RenderPrep::Ready(drawable)
    }

    fn render(&mut self, _prepared: &mut u32, _info: &crate::frame::host_step::StepInfo) -> bool {
        false
    }

    fn submit_and_present(
        &mut self,
        _prepared: u32,
        _info: &crate::frame::host_step::StepInfo,
    ) -> crate::time::Instant {
        self.presents += 1;
        self.at
    }

    fn present_targets(&mut self) -> (Option<&mut crate::frame::clock::FrameClock>, &mut crate::runtime::RuntimeCore) {
        (Some(&mut self.clock), self.rt.core_mut())
    }

    fn settle(&mut self, _submitted: crate::time::Instant, info: &crate::frame::host_step::StepInfo) {
        let moving = info.animating
            || super::window_motion_keeps_pacing(
                self.hidden,
                super::motion_moving(&self.frame_move, &self.opacity),
                super::opacity_pending_core(self.rt.core(), &self.opacity),
            );
        self.idle = crate::window::surface::Presented::settle_with_policy(
            &mut self.presented,
            self.rt.core(),
            &self.cfg,
            sample_surface(),
            moving,
            None,
            !self.hidden,
            false,
            true,
        );
    }
}

#[test]
fn motion_split_separates_opacity_from_geometry_while_keeping_combined_helpers() {
    use std::sync::Arc;
    use crate::live::{Bound, Live, Property, Wake};
    use crate::window::frame::{FrameAnim, FrameRequest};
    use crate::window::opacity::{OpacityRequest, WindowOpacity};
    use crate::window::surface::{FrameDecision, LoopGate, PoseGate, TouchKind, decide_frame_path};
    use rune_motion::Spring;

    let mut rt = sample_runtime(crate::time::now());
    let mut frame_move = None;
    let mut opacity = WindowOpacity::new();
    let spring = Spring::new(0.2, 0.0);

    assert!(!super::frame_move_moving_core(&frame_move));
    assert!(!super::frame_move_pending_core(rt.core()));
    assert!(!super::opacity_pending_core(rt.core(), &opacity));
    assert!(!super::motion_moving(&frame_move, &opacity));
    assert!(!super::motion_pending(rt.core(), &opacity));

    // Pending `window_opacity` counts as opacity + combined pending, not geometry pending.
    rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.4, Some(spring)));
    assert!(super::opacity_pending_core(rt.core(), &opacity));
    assert!(super::motion_pending(rt.core(), &opacity));
    assert!(!super::frame_move_pending_core(rt.core()));

    // Pending bound `Live<f32>` wake also marks opacity pending without blocking geometry gates.
    rt.core_mut().host.window_opacity = None;
    let live = Live::new(1.0_f32);
    let wake = Wake::new(Arc::new(|| {}));
    wake.visible(true);
    let bound = Bound::new(live.smooth(spring).rest(spring), Property::Opacity);
    opacity.bind(bound, 0.0, false, true, Some(wake));
    live.set(0.5);
    assert!(opacity.take_wake());
    assert!(super::opacity_pending_core(rt.core(), &opacity));
    assert!(!super::frame_move_pending_core(rt.core()));

    // Active opacity fade counts as combined moving, leaving `LoopOnly` and `PoseOnly` open.
    opacity.set(OpacityRequest::new(0.0, Some(spring)), 0.0, false, true);
    assert!(opacity.is_animating());
    assert!(super::motion_moving(&frame_move, &opacity));
    assert!(!super::frame_move_moving_core(&frame_move));
    let gate = LoopGate {
        untouched: true,
        window_frame_pending: super::frame_move_pending_core(rt.core()),
        frame_moving: super::frame_move_moving_core(&frame_move),
        ..LoopGate::default()
    };
    assert!(gate.allowed());
    assert_eq!(decide_frame_path(gate, PoseGate::default()), FrameDecision::LoopOnly);
    assert_eq!(
        decide_frame_path(
            gate,
            PoseGate {
                touch: TouchKind::WheelOnly,
                has_active_retained: true,
                runtime_allows_pose: true,
                srgb_matches: true,
                ..PoseGate::default()
            },
        ),
        FrameDecision::PoseOnly,
    );

    // Geometry `Jumped` is not moving; `window_frame` pending and `Moving` block `LoopGate`.
    opacity.set(OpacityRequest::new(1.0, None), 0.1, false, false);
    frame_move = Some(super::super::stepping::FrameMove::jumped((320.0, 200.0)));
    assert!(!super::frame_move_moving_core(&frame_move));
    assert!(!super::motion_moving(&frame_move, &opacity));

    rt.core_mut().host.window_frame = Some(FrameRequest { size: Some((320.0, 200.0)), ..Default::default() });
    assert!(super::frame_move_pending_core(rt.core()));
    assert!(super::motion_pending(rt.core(), &opacity));
    assert!(!super::opacity_pending_core(rt.core(), &opacity));
    let blocked_pending = LoopGate {
        untouched: true,
        window_frame_pending: super::frame_move_pending_core(rt.core()),
        ..LoopGate::default()
    };
    assert!(!blocked_pending.allowed());
    assert_eq!(decide_frame_path(blocked_pending, PoseGate::default()), FrameDecision::Full);

    let anim = FrameAnim::new(None, 0.0, [10.0, 20.0, 300.0, 200.0], [0.0; 4], [30.0, 40.0, 300.0, 200.0]);
    frame_move = Some(super::super::stepping::FrameMove::animating(anim, [10.0, 20.0]));
    assert!(super::frame_move_moving_core(&frame_move));
    assert!(super::motion_moving(&frame_move, &opacity));
    let blocked_moving = LoopGate {
        untouched: true,
        frame_moving: super::frame_move_moving_core(&frame_move),
        ..LoopGate::default()
    };
    assert!(!blocked_moving.allowed());
    assert_eq!(decide_frame_path(blocked_moving, PoseGate::default()), FrameDecision::Full);
}

#[test]
fn wake_pacing_preserves_loop_frame_for_opacity_and_opacity_only_live_wakes() {
    use super::super::events::{note_wake_pacing, resolve_live_wake_touch};
    use crate::live::{Bound, Live, Property};
    use crate::window::WakeEvent;
    use crate::window::opacity::OpacityRequest;
    use crate::window::surface::{LoopFrame, TimerFrame, TouchKind};
    use rune_motion::Spring;

    let now = crate::time::now();
    let spring = Spring::new(0.2, 0.0);

    // `WakeEvent::Opacity` clears `TimerFrame` quiet without touching `LoopFrame`.
    let mut timer = TimerFrame::default();
    let mut loops = LoopFrame::default();
    timer.asked_quiet_app();
    note_wake_pacing(&WakeEvent::Opacity(0, OpacityRequest::new(0.3, Some(spring))), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert_eq!(loops.touch, TouchKind::Untouched);

    loops.touched_wheel();
    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::Opacity(0, OpacityRequest::new(0.6, Some(spring))), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert_eq!(loops.touch, TouchKind::WheelOnly);

    // `WakeEvent::BindOpacity` likewise clears `TimerFrame` quiet and keeps `LoopFrame` untouched.
    let live = Live::new(1.0_f32);
    let bound = Bound::new(live.smooth(spring).rest(spring), Property::Opacity);
    loops = LoopFrame::default();
    timer = TimerFrame::default();
    timer.asked_quiet_app();
    note_wake_pacing(&WakeEvent::BindOpacity(0, Box::new(bound)), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert_eq!(loops.touch, TouchKind::Untouched);

    // Standalone `note_wake_pacing` keeps marking `WakeEvent::Live` as `Other` (existing contract).
    timer.asked_quiet_app();
    note_wake_pacing(&WakeEvent::Live(0), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert_eq!(loops.touch, TouchKind::Other);

    // `resolve_live_wake_touch` restores `Untouched` / `WheelOnly` when no runtime live work waits.
    assert_eq!(resolve_live_wake_touch(TouchKind::Untouched, false), TouchKind::Untouched);
    assert_eq!(resolve_live_wake_touch(TouchKind::WheelOnly, false), TouchKind::WheelOnly);
    assert_eq!(resolve_live_wake_touch(TouchKind::Other, false), TouchKind::Other);
    assert_eq!(resolve_live_wake_touch(TouchKind::Untouched, true), TouchKind::Other);
    assert_eq!(resolve_live_wake_touch(TouchKind::WheelOnly, true), TouchKind::Other);
    assert_eq!(resolve_live_wake_touch(TouchKind::Other, true), TouchKind::Other);
}

#[test]
fn host_step_quiet_timer_fades_opacity_with_zero_acquires_and_preserves_idle_stamp() {
    use super::super::draw::quiet::UnchangedPacing;
    use crate::frame::host_step::Outcome;
    use crate::window::opacity::OpacityRequest;
    use crate::window::surface::Presented;
    use rune_motion::Spring;

    let mut host = FakeOpacityHost::new(crate::time::now());
    host.rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.0, Some(Spring::new(0.2, 0.0))));

    // Frame 0 (`!Presented::has_shown`) must still draw and present once.
    assert_eq!(host.run_at(0.0), Outcome::Presented);
    assert_eq!((host.acquires, host.presents), (1, 1));
    assert!(Presented::has_shown(&host.presented));
    assert!(host.opacity.is_animating());
    assert!(host.rt.core().host.window_resting);

    let stamp0 = host.rt.core().compute_idle_paint_stamp();
    host.rt.core_mut().host.window_resting = false;
    assert!(host.rt.core().compute_idle_paint_stamp() != stamp0, "window_resting must enter IdlePaintStamp");
    host.rt.core_mut().host.window_resting = true;

    host.seam.calls.clear();
    let mut prev = host.opacity.current();
    let mut saw_mid = false;
    let mut landed = false;
    for k in 1..=240 {
        let outcome = host.run_at(k as f64 / 60.0);
        assert_eq!(outcome, Outcome::Unchanged, "tick {k} must stay in Gate::QuietTimer");
        assert_eq!((host.acquires, host.presents), (1, 1), "tick {k} must not acquire or present");
        assert!(host.rt.core().host.window_resting, "tick {k} must keep window_resting true");
        assert!(host.rt.core().compute_idle_paint_stamp() == stamp0, "tick {k} must keep IdlePaintStamp invariant");
        let cur = host.opacity.current();
        assert!(cur <= prev + 1e-6, "tick {k}: expected monotonic fade {cur} <= {prev}");
        if cur > 0.05 && cur < 0.95 {
            saw_mid = true;
        }
        prev = cur;
        if host.opacity.is_animating() {
            assert_eq!(host.last_pacing, Some(UnchangedPacing::KeepActive { request_immediate_redraw: false }));
            assert!(!host.zero_hittest);
        } else {
            assert_eq!(cur, 0.0);
            assert_eq!(host.last_pacing, Some(UnchangedPacing::CoastToIdle));
            assert!(host.idle && Presented::is_valid(&host.presented));
            landed = true;
            break;
        }
    }
    assert!(saw_mid && landed, "fade must sample intermediate values and settle");
    assert_eq!(host.seam.calls.iter().filter(|c| **c == Call::Hittest(false)).count(), 1);
    assert_eq!(host.seam.calls.last(), Some(&Call::Alpha(0.0, true)));
}

#[test]
fn host_step_quiet_timer_steps_live_opacity_snap_set_and_pulse_without_acquires() {
    use std::sync::Arc;
    use std::time::Duration;
    use super::super::draw::quiet::UnchangedPacing;
    use crate::frame::host_step::Outcome;
    use crate::live::{Bound, Live, Property, Wake};
    use rune_motion::Spring;

    let mut host = FakeOpacityHost::new(crate::time::now());
    assert_eq!(host.run_at(0.0), Outcome::Presented);
    assert_eq!((host.acquires, host.presents), (1, 1));

    let live = Live::new(1.0_f32);
    let wake = Wake::new(Arc::new(|| {}));
    wake.visible(true);
    let bound = Bound::new(live.smooth(Spring::new(0.18, 0.0)).rest(Spring::new(0.12, 0.0)), Property::Opacity);
    host.opacity.bind(bound, 0.0, false, true, Some(wake));
    let _ = host.opacity.take_native_dirty();
    host.seam.calls.clear();

    // 1. `Snap` to 0.0 lands immediately with `Hittest(false)` and `CoastToIdle`.
    assert!(live.snap(0.0));
    assert!(host.opacity.take_wake());
    assert_eq!(host.run_at(1.0 / 60.0), Outcome::Unchanged);
    assert_eq!(host.opacity.current(), 0.0);
    assert_eq!(host.seam.calls, vec![Call::Hittest(false), Call::Alpha(0.0, true)]);
    assert_eq!(host.last_pacing, Some(UnchangedPacing::CoastToIdle));
    assert_eq!((host.acquires, host.presents), (1, 1));

    // 2. `Set` to 0.8 steps smoothly upward, restores hit-testing once, then coasts to idle.
    host.seam.calls.clear();
    live.set(0.8);
    assert!(host.opacity.take_wake());
    let mut t = 2.0 / 60.0;
    let mut settled_set = false;
    for _ in 0..240 {
        assert_eq!(host.run_at(t), Outcome::Unchanged);
        if !host.opacity.is_animating() {
            settled_set = true;
            break;
        }
        assert_eq!(host.last_pacing, Some(UnchangedPacing::KeepActive { request_immediate_redraw: false }));
        t += 1.0 / 60.0;
    }
    assert!(settled_set && (host.opacity.current() - 0.8).abs() < 1e-6);
    assert_eq!(host.seam.calls.iter().filter(|c| **c == Call::Hittest(true)).count(), 1);
    assert_eq!(host.last_pacing, Some(UnchangedPacing::CoastToIdle));

    // 3. `Pulse` dips to active, holds, and returns to rest with zero acquires/presents.
    live.pulse(0.2, 0.9, Duration::from_millis(100));
    assert!(host.opacity.take_wake());
    let mut saw_dip = false;
    let mut settled_pulse = false;
    for _ in 0..300 {
        t += 1.0 / 60.0;
        assert_eq!(host.run_at(t), Outcome::Unchanged);
        if host.opacity.current() < 0.6 {
            saw_dip = true;
        }
        if !host.opacity.is_animating() {
            settled_pulse = true;
            break;
        }
    }
    assert!(saw_dip && settled_pulse && (host.opacity.current() - 0.9).abs() < 1e-6);
    assert_eq!(host.last_pacing, Some(UnchangedPacing::CoastToIdle));
    assert_eq!((host.acquires, host.presents), (1, 1));
}

#[test]
fn quiet_changed_steps_opacity_once_and_post_step_latch_handles_pairing_and_timestamp() {
    use super::super::draw::quiet::UnchangedPacing;
    use crate::frame::clock::RESUME_STEP;
    use crate::frame::host_step::Outcome;
    use crate::window::frame::FrameRequest;
    use crate::window::opacity::{OpacityRequest, WindowOpacity};
    use rune_motion::Spring;

    let spring = Spring::new(0.25, 0.0);
    let mut host = FakeOpacityHost::new(crate::time::now());
    assert_eq!(host.run_at(0.0), Outcome::Presented);

    // 1. `Event::QuietChanged` upgrades to acquire without double-stepping `step_opacity_core`.
    host.rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.2, Some(spring)));
    host.mutate_in_quiet = true;
    let steps_before = host.opacity_steps;
    assert_eq!(host.run_at(1.0 / 60.0), Outcome::Presented);
    assert_eq!(host.quiet_will_draw, 1);
    assert_eq!(host.opacity_steps, steps_before + 1, "QuietChanged must not call before_acquire");
    assert_eq!((host.acquires, host.presents), (2, 2));

    // 2. Standalone post-step `window_opacity` latches at `at - RESUME_STEP` with zero acquires.
    host.opacity.set(OpacityRequest::new(1.0, None), 1.9, false, false);
    host.from_display_tick = true;
    host.post_step_opacity = Some(OpacityRequest::new(0.0, Some(spring)));
    let latch_t = 2.0;
    assert_eq!(host.run_at(latch_t), Outcome::Unchanged);
    host.from_display_tick = false;
    assert!(host.rt.core().host.window_opacity.is_none());
    assert!(host.opacity.is_animating());
    assert_eq!(host.last_pacing, Some(UnchangedPacing::KeepActive { request_immediate_redraw: false }));
    assert_eq!((host.acquires, host.presents), (2, 2));

    let sample_t = latch_t + 1.0 / 60.0;
    assert_eq!(host.run_at(sample_t), Outcome::Unchanged);
    let mut reference = WindowOpacity::new();
    reference.set(OpacityRequest::new(0.0, Some(spring)), latch_t - RESUME_STEP, false, true);
    let _ = reference.step(sample_t, false, true);
    assert!((host.opacity.current() - reference.current()).abs() < 1e-6);

    // Zero `frame_secs_at` safely shifts into negative `f64` start time without underflow.
    let mut rt_zero = sample_runtime(crate::time::now());
    let mut op_zero = WindowOpacity::new();
    rt_zero.core_mut().host.window_opacity = Some(OpacityRequest::new(0.0, Some(spring)));
    assert!(super::latch_post_frame_opacity_core(rt_zero.core_mut(), &mut op_zero, 0.0, true));
    assert!(rt_zero.core().host.window_opacity.is_none() && op_zero.is_animating());
    assert!(op_zero.step(RESUME_STEP, false, true).is_some() && op_zero.current() < 1.0);

    // 3. Paired `window_frame` + `window_opacity` defers latching so `QuietChanged` shares one start.
    host.opacity.set(OpacityRequest::new(1.0, None), 2.5, false, false);
    host.from_display_tick = true;
    host.post_step_frame = Some(FrameRequest { size: Some((400.0, 300.0)), ..Default::default() });
    host.post_step_opacity = Some(OpacityRequest::new(0.25, Some(spring)));
    assert_eq!(host.run_at(3.0), Outcome::Presented);
    host.from_display_tick = false;
    assert_eq!(host.quiet_will_draw, 2);
    assert!(host.rt.core().host.window_frame.is_some());
    assert!(host.rt.core().host.window_opacity.is_some());
    assert_eq!((host.acquires, host.presents), (3, 3));
}

#[test]
fn live_resize_pending_opacity_keeps_pacing_and_applies_on_end() {
    use std::sync::Arc;
    use super::super::draw::quiet::UnchangedPacing;
    use crate::frame::host_step::Outcome;
    use crate::live::{Bound, Live, Property, Wake};
    use rune_motion::Spring;

    // Hidden windows never keep pacing alive solely for pending opacity.
    assert!(!super::window_motion_keeps_pacing(true, false, true));
    assert!(super::window_motion_keeps_pacing(true, true, false));
    assert!(super::window_motion_keeps_pacing(false, false, true));
    assert!(!super::window_motion_keeps_pacing(false, false, false));

    let mut host = FakeOpacityHost::new(crate::time::now());
    assert_eq!(host.run_at(0.0), Outcome::Presented);

    let live = Live::new(1.0_f32);
    let wake = Wake::new(Arc::new(|| {}));
    wake.visible(true);
    let spring = Spring::new(0.2, 0.0);
    host.opacity.bind(Bound::new(live.smooth(spring).rest(spring), Property::Opacity), 0.0, false, true, Some(wake));
    let _ = host.opacity.take_native_dirty();
    host.seam.calls.clear();

    // During matching-surface live resize, `Live::snap` is deferred, does not acquire, and keeps pacing active.
    host.live_resize = true;
    assert!(live.snap(0.25));
    assert!(host.opacity.take_wake());
    assert_eq!(host.run_at(1.0 / 60.0), Outcome::Unchanged);
    assert_eq!((host.acquires, host.presents), (1, 1));
    assert_eq!(host.opacity.current(), 1.0);
    assert!(host.opacity.has_pending_live());
    assert_eq!(host.last_pacing, Some(UnchangedPacing::KeepActive { request_immediate_redraw: false }));

    // Once live resize ends, the pending snap applies cleanly on `Gate::QuietTimer` and settles.
    host.live_resize = false;
    assert_eq!(host.run_at(2.0 / 60.0), Outcome::Unchanged);
    assert_eq!((host.acquires, host.presents), (1, 1));
    assert_eq!(host.opacity.current(), 0.25);
    assert!(!host.opacity.has_pending_live());
    assert_eq!(host.seam.calls, vec![Call::Alpha(0.25, false)]);
    assert_eq!(host.last_pacing, Some(UnchangedPacing::CoastToIdle));
}

#[test]
fn drawable_promotion_ignores_opacity_monotonic_step_clamps_and_prepoll_pair_draws() {
    use super::super::draw::settle::frame_promotes_drawables_for_geometry;
    use crate::frame::host_step::Outcome;
    use crate::window::frame::FrameRequest;
    use crate::window::opacity::{OpacityRequest, WindowOpacity};
    use crate::window::surface::Presented;
    use rune_motion::Spring;

    let spring = Spring::new(0.25, 0.0);

    // 1. Drawable promotion ignores pending `window_opacity`, animating opacity, and idle tracing.
    let mut rt = sample_runtime(crate::time::now());
    rt.frame(0.0);
    rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.2, Some(spring)));
    assert!(!Presented::runtime_idle(rt.core(), false, None), "pacing idle must still see pending opacity");
    assert!(!frame_promotes_drawables_for_geometry(rt.core(), false, false, false, None));
    assert!(rt.core().host.window_opacity.is_some(), "window_opacity must be restored for post-frame latch");

    rt.core_mut().host.window_opacity = None;
    let mut op = WindowOpacity::new();
    op.set(OpacityRequest::new(0.0, Some(spring)), 0.0, false, true);
    assert!(op.is_animating());
    assert!(!frame_promotes_drawables_for_geometry(rt.core(), false, false, false, None));
    assert!(frame_promotes_drawables_for_geometry(rt.core(), true, false, true, None));
    assert!(!frame_promotes_drawables_for_geometry(rt.core(), false, true, false, None));
    assert!(frame_promotes_drawables_for_geometry(rt.core(), true, true, true, None));
    rt.core_mut().host.window_frame = Some(FrameRequest { size: Some((320.0, 220.0)), ..Default::default() });
    assert!(frame_promotes_drawables_for_geometry(rt.core(), false, false, false, None));

    // 2. `step_opacity_core` never samples backward when an immediate redraw follows a future target.
    rt.core_mut().host.window_frame = None;
    assert!(super::step_opacity_core(rt.core_mut(), &mut op, 0.08, true));
    let at_08 = op.current();
    assert!(at_08 < 1.0 && at_08 > 0.0);
    assert!(!super::step_opacity_core(rt.core_mut(), &mut op, 0.02, true));
    assert_eq!(op.current().to_bits(), at_08.to_bits());
    assert!(super::step_opacity_core(rt.core_mut(), &mut op, 0.12, true));
    let at_12 = op.current();
    assert!(at_12 < at_08);
    assert_eq!(op.clamp_step_time(f64::NAN), 0.12);
    // Mid-flight retarget with a backward timestamp stays continuous at the 0.12 sample.
    rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.9, Some(spring)));
    let _ = super::step_opacity_core(rt.core_mut(), &mut op, 0.05, true);
    assert!((op.current() - at_12).abs() < 1e-6);

    // 3. Paired `window_frame` + `window_opacity` queued during pre-poll routes to `Gate::Draw`.
    let mut host = FakeOpacityHost::new(crate::time::now());
    assert_eq!(host.run_at(0.0), Outcome::Presented);
    host.pre_poll_pair = true;
    assert_eq!(host.run_at(1.0 / 60.0), Outcome::Presented);
    assert_eq!(host.quiet_will_draw, 0, "paired pre-poll requests must select Gate::Draw directly");
    assert_eq!((host.acquires, host.presents), (2, 2));
    assert!(host.rt.core().host.window_frame.is_some());
}

#[test]
fn post_step_latch_retarget_does_not_rewind_while_fresh_fade_backdates() {
    use crate::frame::clock::RESUME_STEP;
    use crate::window::opacity::{OpacityRequest, WindowOpacity};
    use rune_motion::Spring;

    let spring = Spring::new(0.4, 0.0);
    let mut rt = sample_runtime(crate::time::now());

    // 1. In-flight fade stepped at 0.08 and retargeted via post-step latch at 0.08 must not rewind.
    let mut op = WindowOpacity::new();
    let mut reference = WindowOpacity::new();
    let mut rewound = WindowOpacity::new();
    for state in [&mut op, &mut reference, &mut rewound] {
        state.set(OpacityRequest::new(0.0, Some(spring)), 0.0, false, true);
        let _ = state.take_native_dirty();
        let _ = state.step(0.08, false, true);
    }
    let at_08 = op.current();
    assert!(at_08 > 0.2 && at_08 < 0.95);

    rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.9, Some(spring)));
    let dirty = super::latch_post_frame_opacity_core(rt.core_mut(), &mut op, 0.08, true);
    assert!(!dirty, "retargeting at current sampled time must stay continuous without flushing a rewind");
    assert_eq!(op.current().to_bits(), at_08.to_bits());

    reference.set(OpacityRequest::new(0.9, Some(spring)), 0.08, false, true);
    rewound.set(OpacityRequest::new(0.9, Some(spring)), 0.08 - RESUME_STEP, false, true);
    let mut saw_rewound_gap = false;
    for t in [0.09, 0.15] {
        let _ = super::step_opacity_core(rt.core_mut(), &mut op, t, true);
        let _ = reference.step(t, false, true);
        let _ = rewound.step(t, false, true);
        assert!((op.current() - reference.current()).abs() < 1e-6, "t={t}: must match non-rewound track");
        if (op.current() - rewound.current()).abs() > 1e-4 {
            saw_rewound_gap = true;
        }
    }
    assert!(saw_rewound_gap, "backdated start must diverge from non-rewound retarget");

    // 2. Retargeting at a backward timestamp (after a future display target) also clamps forward.
    let at_15 = op.current();
    rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.1, Some(spring)));
    assert!(!super::latch_post_frame_opacity_core(rt.core_mut(), &mut op, 0.10, true));
    assert_eq!(op.current().to_bits(), at_15.to_bits());

    // 3. Brand-new fade from rest still backdates to `t - RESUME_STEP` even when `last_step == Some(t)`.
    let _ = super::step_opacity_core(rt.core_mut(), &mut op, 2.0, true);
    assert!(!op.is_animating());
    let rest_val = op.current();
    rt.core_mut().host.window_opacity = Some(OpacityRequest::new(0.85, Some(spring)));
    let _ = super::latch_post_frame_opacity_core(rt.core_mut(), &mut op, 2.0, true);
    assert!(op.is_animating());
    let mut fresh_ref = WindowOpacity::new();
    fresh_ref.set(OpacityRequest::new(rest_val, None), 1.9, false, false);
    fresh_ref.set(OpacityRequest::new(0.85, Some(spring)), 2.0 - RESUME_STEP, false, true);
    let _ = super::step_opacity_core(rt.core_mut(), &mut op, 2.02, true);
    let _ = fresh_ref.step(2.02, false, true);
    assert!((op.current() - fresh_ref.current()).abs() < 1e-6);
}