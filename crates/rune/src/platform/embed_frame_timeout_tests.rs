use std::collections::VecDeque;

use super::*;
use crate::frame::clock::FrameClock;
use crate::{AccessibilityLink, Cx, El, Env, Key, KeyEvent, Runtime, Tx, el, oklch};

#[derive(Default)]
struct TimeoutState {
    presses: u32,
    polls: u32,
    show_badge: bool,
    switch_blend: bool,
    send_key_on_poll: bool,
}

struct TimeoutSurface {
    rt: Runtime<TimeoutState>,
    clock: FrameClock,
    health: EmbedSurfaceHealth,
    renderer_srgb: bool,
    acquires: VecDeque<Acquire<u32>>,
    presented_instances: Vec<usize>,
}

impl TimeoutSurface {
    fn new(start: Instant) -> Self {
        fn view(s: &TimeoutState, cx: &mut Cx<TimeoutState>) -> El {
            let visible = s.presses > 0 || s.show_badge || cx.a11y_active();
            el().size(40.0, 20.0).children(
                visible.then(|| el().key("badge").size(10.0, 10.0).fill(oklch(0.6, 0.15, 220.0))),
            )
        }
        fn poll(s: &mut TimeoutState, _: f64, tx: &mut Tx) -> bool {
            s.polls += 1;
            if std::mem::take(&mut s.switch_blend) {
                tx.set_srgb_blend(false);
            }
            if std::mem::take(&mut s.send_key_on_poll) {
                tx.send_key(KeyEvent::from(Key::Enter));
            }
            false
        }
        fn on_key(s: &mut TimeoutState, ev: &KeyEvent, tx: &mut Tx) -> bool {
            if ev.key == Key::Enter {
                s.presses += 1;
                tx.instant();
                true
            } else {
                false
            }
        }
        let mut rt = Runtime::new(TimeoutState::default(), view, (40.0, 20.0), Env::default());
        rt.set_system_reduced_motion(true);
        rt.poll = Some(poll);
        rt.on_key = Some(on_key);
        rt.wall_start = Some(start);
        rt.set_srgb_blend(true);
        Self {
            rt,
            clock: FrameClock::new(start),
            health: EmbedSurfaceHealth::default(),
            renderer_srgb: true,
            acquires: VecDeque::new(),
            presented_instances: Vec::new(),
        }
    }

    fn settle_initial(&mut self) -> usize {
        self.acquires = VecDeque::from([Acquire::Ready(1)]);
        let first = run_embed_frame(self);
        assert!(first.drew && !first.animating, "initial frame must settle cleanly");
        assert!(!self.rt.core().stale(), "settled runtime must not be stale");
        self.rt.core().instances.len()
    }
}

impl EmbedSurface for TimeoutSurface {
    type Drawable = u32;
    type Prepared = u32;

    fn suspended(&self) -> bool { false }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.health }
    fn renderer_srgb_blend(&self) -> bool { self.renderer_srgb }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }

    fn reblend(&mut self) -> bool {
        self.renderer_srgb = self.rt.core().srgb_blend();
        true
    }

    fn acquire(&mut self) -> Acquire<u32> {
        self.acquires.pop_front().unwrap_or(Acquire::Ready(99))
    }

    fn prepare(&mut self, drawable: u32) -> u32 { drawable }
    fn compositor_animating(&self) -> bool { false }

    fn render(&mut self, _prepared: &mut u32, _dt: f64, _update_ms: f64) -> bool {
        self.presented_instances.push(self.rt.core().instances.len());
        false
    }

    fn submit_and_present(&mut self, _prepared: u32) -> Instant { crate::time::now() }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.clock, self.rt.core_mut())
    }

    fn with_driver<R>(
        &mut self,
        f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R,
    ) -> R {
        let (rt, mut app) = self.rt.split_mut();
        f(&mut self.clock, rt, &mut app)
    }
}

#[test]
fn embed_surface_health_retries_timeout_and_outdated_within_shared_bound() {
    let mut health = EmbedSurfaceHealth::default();
    assert_eq!(health, EmbedSurfaceHealth::Ready);

    // Consecutive Timeout misses retry EMBED_MAX_LOST_RETRIES - 1 times, then give up.
    for expected in 1..EMBED_MAX_LOST_RETRIES {
        assert!(
            health.step(EmbedSurfaceEvent::Missed(Missed::Timeout)),
            "timeout attempt {expected} should request retry"
        );
        assert_eq!(health, EmbedSurfaceHealth::Retrying { failures: expected });
    }
    assert!(!health.step(EmbedSurfaceEvent::Missed(Missed::Timeout)));
    assert_eq!(health, EmbedSurfaceHealth::GaveUp);
    assert!(!health.step(EmbedSurfaceEvent::Missed(Missed::Timeout)));
    assert_eq!(health, EmbedSurfaceHealth::GaveUp);

    // Presented resets GaveUp back to Ready.
    assert!(!health.step(EmbedSurfaceEvent::Presented));
    assert_eq!(health, EmbedSurfaceHealth::Ready);

    // Alternating Timeout and Outdated share one retry budget so they cannot spin indefinitely.
    for i in 1..EMBED_MAX_LOST_RETRIES {
        let miss = if i % 2 == 1 { Missed::Timeout } else { Missed::Outdated };
        assert!(health.step(EmbedSurfaceEvent::Missed(miss)));
        assert_eq!(health, EmbedSurfaceHealth::Retrying { failures: i });
    }
    assert!(!health.step(EmbedSurfaceEvent::Missed(Missed::Timeout)));
    assert_eq!(health, EmbedSurfaceHealth::GaveUp);

    // Resized resets GaveUp back to Ready.
    assert!(!health.step(EmbedSurfaceEvent::Resized));
    assert_eq!(health, EmbedSurfaceHealth::Ready);

    // Occluded does not request retry or alter failure state.
    assert!(!health.step(EmbedSurfaceEvent::Missed(Missed::Occluded)));
    assert_eq!(health, EmbedSurfaceHealth::Ready);
    assert!(health.step(EmbedSurfaceEvent::Missed(Missed::Timeout)));
    assert!(!health.step(EmbedSurfaceEvent::Missed(Missed::Occluded)));
    assert_eq!(health, EmbedSurfaceHealth::Retrying { failures: 1 });

    // Unconfigured immediately transitions to GaveUp without requesting retry.
    assert!(!health.step(EmbedSurfaceEvent::Missed(Missed::Unconfigured)));
    assert_eq!(health, EmbedSurfaceHealth::GaveUp);
    assert!(!health.step(EmbedSurfaceEvent::Missed(Missed::Occluded)));
    assert_eq!(health, EmbedSurfaceHealth::GaveUp);
}

#[test]
fn timeout_miss_with_pending_input_requests_retry_and_presents_committed_frame() {
    let start = crate::time::now();
    let mut surface = TimeoutSurface::new(start);
    let initial_instances = surface.settle_initial();
    let clock_before = surface.clock.last();
    let commits_before = surface.rt.core().stats.commits;

    surface.rt.key(KeyEvent::from(Key::Enter));
    assert!(surface.rt.core().has_pending_input());

    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let missed = run_embed_frame(&mut surface);
    assert_eq!(surface.rt.state.presses, 1, "covered_wake must handle pending input");
    assert!(surface.rt.core().stats.commits > commits_before, "covered_wake must commit input");
    assert!(!surface.rt.core().commit.dirty, "hidden_timer_frame clears commit.dirty");
    assert!(!surface.rt.core().stale(), "runtime reports clean after covered commit");
    assert!(!surface.rt.core().has_pending_input());
    assert!(!surface.rt.core().animating);
    assert_eq!(surface.clock.last(), clock_before, "missed timeout must not advance FrameClock");
    assert!(!missed.drew);
    assert!(
        missed.animating,
        "transient Missed::Timeout must request a retry tick instead of stranding the commit"
    );
    assert_eq!(surface.health, EmbedSurfaceHealth::Retrying { failures: 1 });

    let committed_instances = surface.rt.core().instances.len();
    assert!(committed_instances > initial_instances, "committed badge must emit instances");

    // Next display-link tick acquires a drawable and presents the already-committed scene.
    surface.acquires = VecDeque::from([Acquire::Ready(2)]);
    let presented = run_embed_frame(&mut surface);
    assert!(presented.drew && !presented.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::Ready);
    assert_eq!(surface.presented_instances, vec![initial_instances, committed_instances]);
}

#[test]
fn timeout_miss_with_poll_follow_up_requests_retry_and_presents_committed_frame() {
    let start = crate::time::now();
    let mut surface = TimeoutSurface::new(start);
    let initial_instances = surface.settle_initial();
    let commits_before = surface.rt.core().stats.commits;

    surface.rt.state.send_key_on_poll = true;
    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let missed = run_embed_frame(&mut surface);
    assert_eq!(surface.rt.state.presses, 1, "poll follow-up key must run inside covered_wake");
    assert!(surface.rt.core().stats.commits > commits_before);
    assert!(!surface.rt.core().commit.dirty);
    assert!(!surface.rt.core().stale());
    assert!(!missed.drew && missed.animating, "poll follow-up commit must not strand on timeout");
    assert_eq!(surface.health, EmbedSurfaceHealth::Retrying { failures: 1 });

    let committed_instances = surface.rt.core().instances.len();
    assert!(committed_instances > initial_instances);

    surface.acquires = VecDeque::from([Acquire::Ready(2)]);
    let presented = run_embed_frame(&mut surface);
    assert!(presented.drew && !presented.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::Ready);
    assert_eq!(surface.presented_instances, vec![initial_instances, committed_instances]);
}

#[test]
fn timeout_miss_with_a11y_activation_build_requests_retry_and_presents() {
    let start = crate::time::now();
    let mut surface = TimeoutSurface::new(start);
    let initial_instances = surface.settle_initial();
    let commits_before = surface.rt.core().stats.commits;

    surface.rt.update(|s, tx| {
        s.show_badge = true;
        tx.instant();
    });
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(link.receive_core(surface.rt.core_mut(), "Embed"));

    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let missed = run_embed_frame(&mut surface);
    assert!(surface.rt.core().stats.commits > commits_before, "a11y activation must commit");
    assert!(!surface.rt.core().commit.dirty);
    assert!(!surface.rt.core().stale());
    assert!(!missed.drew && missed.animating, "a11y activation commit must not strand on timeout");
    assert_eq!(surface.health, EmbedSurfaceHealth::Retrying { failures: 1 });

    let committed_instances = surface.rt.core().instances.len();
    assert!(committed_instances > initial_instances);

    surface.acquires = VecDeque::from([Acquire::Ready(2)]);
    let presented = run_embed_frame(&mut surface);
    assert!(presented.drew && !presented.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::Ready);
    assert_eq!(surface.presented_instances, vec![initial_instances, committed_instances]);
}

#[test]
fn post_step_reacquire_timeout_requests_retry_without_double_step() {
    let start = crate::time::now();
    let mut surface = TimeoutSurface::new(start);
    surface.rt.state.switch_blend = true;
    surface.acquires = VecDeque::from([Acquire::Ready(1), Acquire::Missed(Missed::Timeout)]);

    let missed = run_embed_frame(&mut surface);
    assert!(!missed.drew && missed.animating, "post-step Timeout re-acquire must retry");
    assert_eq!(surface.rt.state.polls, 1, "post-step Timeout must not step poll twice");
    assert!(!surface.rt.core().commit.dirty);
    assert!(!surface.rt.core().stale());
    assert_eq!(surface.health, EmbedSurfaceHealth::Retrying { failures: 1 });

    surface.acquires = VecDeque::from([Acquire::Ready(2)]);
    let presented = run_embed_frame(&mut surface);
    assert!(presented.drew && !presented.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::Ready);
}

#[test]
fn consecutive_timeout_misses_stop_animating_at_retry_bound_until_presented_or_resized() {
    let start = crate::time::now();
    let mut surface = TimeoutSurface::new(start);
    let _ = surface.settle_initial();

    for i in 1..EMBED_MAX_LOST_RETRIES {
        surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
        let out = run_embed_frame(&mut surface);
        assert!(!out.drew && out.animating, "timeout attempt {i} should keep ticking to retry");
    }
    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let gave_up = run_embed_frame(&mut surface);
    assert!(!gave_up.drew && !gave_up.animating, "exhausted timeout retries must stop animating");
    assert_eq!(surface.health, EmbedSurfaceHealth::GaveUp);

    // Additional timeout misses while GaveUp must stay idle instead of spinning.
    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let still_idle = run_embed_frame(&mut surface);
    assert!(!still_idle.drew && !still_idle.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::GaveUp);

    // Resize re-arms timeout retries.
    assert!(!surface.health.step(EmbedSurfaceEvent::Resized));
    for _ in 1..EMBED_MAX_LOST_RETRIES {
        surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
        let out = run_embed_frame(&mut surface);
        assert!(!out.drew && out.animating);
    }
    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let gave_up_again = run_embed_frame(&mut surface);
    assert!(!gave_up_again.drew && !gave_up_again.animating);

    // A presented frame also clears GaveUp and re-arms future transient timeout retries.
    surface.acquires = VecDeque::from([Acquire::Ready(2)]);
    let recovered = run_embed_frame(&mut surface);
    assert!(recovered.drew && !recovered.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::Ready);

    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let rearmed = run_embed_frame(&mut surface);
    assert!(!rearmed.drew && rearmed.animating);
}
