use std::collections::VecDeque;
use std::time::Duration;

use super::*;
use crate::frame::clock::FrameClock;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::Kind;
use crate::{Cx, El, Env, Key, KeyEvent, Runtime, Tx, el, oklch};

const FRAME_60HZ: Duration = Duration::from_micros(16_667);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MockCopySrc {
    FramebufferOnly,
    Active,
    PendingDowngrade,
}

#[derive(Default)]
struct PreStepState {
    polls: u32,
    show_badge: bool,
    show_blur: bool,
    switch_blend: bool,
    capture_on_poll: bool,
    wake_span_secs: Option<f64>,
}

struct MockPreStepSurface {
    rt: Runtime<PreStepState>,
    clock: FrameClock,
    observability: crate::frame::stage::HostObservability,
    stage_seq: u64,
    health: EmbedSurfaceHealth,
    suspended: bool,
    size: (u32, u32),
    renderer_srgb: bool,
    reblend_succeeds: bool,
    acquires: VecDeque<Acquire<u32>>,
    #[cfg(not(target_arch = "wasm32"))]
    acquire_delay: Option<Duration>,
    #[cfg(not(target_arch = "wasm32"))]
    last_acquire_us: u64,
    #[cfg(not(target_arch = "wasm32"))]
    copy_src: MockCopySrc,
    #[cfg(not(target_arch = "wasm32"))]
    copy_src_reconfigures: u32,
    #[cfg(not(target_arch = "wasm32"))]
    post_step_upgrades: u32,
    #[cfg(not(target_arch = "wasm32"))]
    detailed_copy_src_log: bool,
    present_advance_secs: f64,
    presented_instances: Vec<usize>,
    log: Vec<String>,
}

impl MockPreStepSurface {
    fn new(start: Instant) -> Self {
        fn view(s: &PreStepState, _: &mut Cx<PreStepState>) -> El {
            let mut root = el().size(40.0, 20.0);
            if s.show_badge {
                root = root.child(el().key("badge").size(10.0, 10.0).fill(oklch(0.6, 0.15, 220.0)));
            }
            if s.show_blur {
                root = root.child(el().key("blur").size(20.0, 12.0).backdrop_blur(4.0));
            }
            root
        }
        fn poll(s: &mut PreStepState, clock: f64, tx: &mut Tx) -> bool {
            s.polls += 1;
            if std::mem::take(&mut s.switch_blend) {
                tx.set_srgb_blend(false);
            }
            if std::mem::take(&mut s.capture_on_poll) {
                tx.capture_frame(|_: &mut PreStepState, _, _| {});
            }
            if let Some(span) = s.wake_span_secs {
                tx.wake_at(clock + span);
            }
            false
        }
        fn on_key(s: &mut PreStepState, ev: &KeyEvent, tx: &mut Tx) -> bool {
            if ev.key == Key::Enter {
                s.show_badge = true;
                tx.instant();
                true
            } else {
                false
            }
        }
        let mut rt = Runtime::new(PreStepState::default(), view, (40.0, 20.0), Env::default());
        rt.set_system_reduced_motion(true);
        rt.poll = Some(poll);
        rt.on_key = Some(on_key);
        rt.wall_start = Some(start);
        rt.set_srgb_blend(true);
        Self {
            rt,
            clock: FrameClock::new(start),
            observability: Default::default(),
            stage_seq: 0,
            health: EmbedSurfaceHealth::default(),
            suspended: false,
            size: (40, 20),
            renderer_srgb: true,
            reblend_succeeds: true,
            acquires: VecDeque::from([Acquire::Ready(1)]),
            #[cfg(not(target_arch = "wasm32"))]
            acquire_delay: None,
            #[cfg(not(target_arch = "wasm32"))]
            last_acquire_us: 0,
            #[cfg(not(target_arch = "wasm32"))]
            copy_src: MockCopySrc::FramebufferOnly,
            #[cfg(not(target_arch = "wasm32"))]
            copy_src_reconfigures: 0,
            #[cfg(not(target_arch = "wasm32"))]
            post_step_upgrades: 0,
            #[cfg(not(target_arch = "wasm32"))]
            detailed_copy_src_log: false,
            present_advance_secs: 0.0,
            presented_instances: Vec::new(),
            log: Vec::new(),
        }
    }

    fn settle_initial(&mut self) -> usize {
        self.acquires = VecDeque::from([Acquire::Ready(1)]);
        let first = run_embed_frame(self);
        assert!(first.drew && !first.animating, "initial frame must settle cleanly");
        assert!(!self.rt.core().stale(), "settled runtime must not be stale");
        self.log.clear();
        self.rt.core().instances.len()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn frame_needs_copy_src(&self) -> bool {
        self.rt.core().has_pending_frame_captures()
            || self.rt.core().instances.iter().any(|i| i.kind() == Some(Kind::BackdropBlur))
    }
}

impl EmbedSurface for MockPreStepSurface {
    type Drawable = u32;
    type Prepared = u32;

    fn suspended(&self) -> bool {
        self.suspended || self.size.0 == 0 || self.size.1 == 0
    }

    fn steps_before_acquire(&self) -> bool {
        true
    }

    fn scope_frame_stages(&mut self) -> crate::frame::stage::StageScopeGuard {
        let seq = (!self.suspended() && self.observability.wants_stages()).then(|| {
            let seq = self.stage_seq;
            self.stage_seq = self.stage_seq.wrapping_add(1);
            seq
        });
        self.observability.scope_stages(seq)
    }

    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth {
        &mut self.health
    }

    fn renderer_srgb_blend(&self) -> bool {
        self.renderer_srgb
    }

    fn rt_srgb_blend(&self) -> bool {
        self.rt.core().srgb_blend()
    }

    fn reblend(&mut self) -> bool {
        self.log.push(format!("reblend:{}", self.reblend_succeeds));
        if self.reblend_succeeds {
            self.renderer_srgb = self.rt.core().srgb_blend();
            true
        } else {
            false
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn sync_copy_src_before_acquire(&mut self) -> bool {
        let needed = self.frame_needs_copy_src();
        let tag = match (self.copy_src, needed) {
            (MockCopySrc::FramebufferOnly, true) => {
                self.copy_src = MockCopySrc::Active;
                self.copy_src_reconfigures += 1;
                "sync_copy_src:enable"
            }
            (MockCopySrc::PendingDowngrade, true) => {
                self.copy_src = MockCopySrc::Active;
                "sync_copy_src:cancel_downgrade"
            }
            (MockCopySrc::PendingDowngrade, false) => {
                self.copy_src = MockCopySrc::FramebufferOnly;
                self.copy_src_reconfigures += 1;
                "sync_copy_src:disable"
            }
            _ => "sync_copy_src:keep",
        };
        if self.detailed_copy_src_log {
            self.log.push(tag.into());
        } else {
            self.log.push("sync_copy_src".into());
        }
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn needs_copy_src_upgrade(&self) -> bool {
        self.copy_src == MockCopySrc::FramebufferOnly && self.frame_needs_copy_src()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn upgrade_copy_src(&mut self) -> bool {
        self.post_step_upgrades += 1;
        self.copy_src = MockCopySrc::Active;
        self.log.push("upgrade_copy_src".into());
        true
    }

    fn acquire(&mut self) -> Acquire<u32> {
        let _acquire = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Acquire);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(delay) = self.acquire_delay {
            let t = crate::time::now();
            std::thread::sleep(delay);
            self.last_acquire_us = t.elapsed().as_micros() as u64;
        }
        let got = self.acquires.pop_front().unwrap_or(Acquire::Ready(99));
        self.log.push(match &got {
            Acquire::Ready(id) => format!("acquire:ok:{id}"),
            Acquire::Missed(m) => format!("acquire:missed:{m:?}"),
        });
        got
    }

    fn prepare(&mut self, drawable: u32) -> u32 {
        self.log.push(format!("prepare:{drawable}"));
        drawable
    }

    fn compositor_animating(&self) -> bool {
        false
    }

    fn render(&mut self, prepared: &mut u32, _dt: f64, _update_ms: f64) -> bool {
        self.log.push(format!("render:{prepared}"));
        self.presented_instances.push(self.rt.core().instances.len());
        let _ = self.rt.core_mut().take_frame_captures();
        false
    }

    fn submit_and_present(&mut self, prepared: u32) -> Instant {
        self.log.push(format!("present:{prepared}"));
        if self.present_advance_secs > 0.0
            && let Some(clock) = self.rt.core_mut().frame.test_clock_mut()
        {
            let next = clock.now() + self.present_advance_secs;
            clock.seek(next);
        }
        crate::time::now()
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.clock, self.rt.core_mut())
    }

    fn with_driver<R>(
        &mut self,
        f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R,
    ) -> R {
        self.log.push("step".into());
        let (rt, mut app) = self.rt.split_mut();
        f(&mut self.clock, rt, &mut app)
    }
}

#[test]
fn prestep_runs_step_reblend_copy_src_and_single_acquire_in_order() {
    let start = crate::time::now();
    let mut surface = MockPreStepSurface::new(start);
    surface.rt.state.switch_blend = true;
    surface.acquires = VecDeque::from([Acquire::Ready(1), Acquire::Ready(2)]);

    let out = run_embed_frame(&mut surface);
    assert!(out.drew);
    assert!(!surface.renderer_srgb && !surface.rt.srgb_blend());
    assert_eq!(surface.rt.state.polls, 1);
    assert_eq!(surface.acquires.len(), 1, "pre-stepped blend switch must acquire only once");

    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(
        surface.log,
        ["step", "reblend:true", "sync_copy_src", "acquire:ok:1", "prepare:1", "render:1", "present:1"]
    );
    #[cfg(target_arch = "wasm32")]
    assert_eq!(
        surface.log,
        ["step", "reblend:true", "acquire:ok:1", "prepare:1", "render:1", "present:1"]
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prestep_upgrades_copy_src_and_cancels_pending_downgrade_in_single_acquire() {
    let start = crate::time::now();
    let mut surface = MockPreStepSurface::new(start);
    surface.detailed_copy_src_log = true;
    let _ = surface.settle_initial();
    assert_eq!(surface.copy_src, MockCopySrc::FramebufferOnly);
    assert_eq!(surface.copy_src_reconfigures, 0);

    // 1. Introducing backdrop_blur upgrades COPY_SRC before the single acquire (no post-step reacquire).
    surface.rt.update(|s, tx| {
        s.show_blur = true;
        tx.instant();
    });
    surface.acquires = VecDeque::from([Acquire::Ready(2), Acquire::Ready(3)]);
    let blur_frame = run_embed_frame(&mut surface);
    assert!(blur_frame.drew);
    assert_eq!(surface.copy_src, MockCopySrc::Active);
    assert_eq!(surface.copy_src_reconfigures, 1);
    assert_eq!(surface.post_step_upgrades, 0, "pre-step sync must avoid post-step COPY_SRC reacquire");
    assert_eq!(surface.acquires.len(), 1, "blur upgrade must consume only one drawable");
    assert_eq!(
        surface.log,
        ["step", "sync_copy_src:enable", "acquire:ok:2", "prepare:2", "render:2", "present:2"]
    );

    // 2. While PendingDowngrade, a freshly queued capture_frame cancels the downgrade with zero reconfigures.
    surface.log.clear();
    surface.copy_src = MockCopySrc::PendingDowngrade;
    surface.rt.update(|s, tx| {
        s.show_blur = false;
        s.capture_on_poll = true;
        tx.instant();
    });
    surface.acquires = VecDeque::from([Acquire::Ready(4), Acquire::Ready(5)]);
    let cap_frame = run_embed_frame(&mut surface);
    assert!(cap_frame.drew);
    assert_eq!(surface.copy_src, MockCopySrc::Active);
    assert_eq!(surface.copy_src_reconfigures, 1, "PendingDowngrade cancellation must not reconfigure");
    assert_eq!(surface.post_step_upgrades, 0);
    assert_eq!(surface.acquires.len(), 1, "cancelled downgrade must consume only one drawable");
    assert_eq!(
        surface.log,
        ["step", "sync_copy_src:cancel_downgrade", "acquire:ok:4", "prepare:4", "render:4", "present:4"]
    );

    // 3. A subsequent plain frame with PendingDowngrade downgrades cleanly before a single acquire.
    surface.log.clear();
    surface.copy_src = MockCopySrc::PendingDowngrade;
    surface.acquires = VecDeque::from([Acquire::Ready(6)]);
    let plain_frame = run_embed_frame(&mut surface);
    assert!(plain_frame.drew);
    assert_eq!(surface.copy_src, MockCopySrc::FramebufferOnly);
    assert_eq!(surface.copy_src_reconfigures, 2);
    assert_eq!(surface.post_step_upgrades, 0);
    assert_eq!(
        surface.log,
        ["step", "sync_copy_src:disable", "acquire:ok:6", "prepare:6", "render:6", "present:6"]
    );
}

#[test]
fn prestep_post_step_timeout_and_outdated_preserve_dirty_commit_without_double_step() {
    for miss in [Missed::Timeout, Missed::Outdated] {
        // 1. Direct dirty non-animated UI commit: single step and single poll (no covered_wake double-step).
        let start = crate::time::now();
        let mut surface = MockPreStepSurface::new(start);
        let initial_instances = surface.settle_initial();
        surface.rt.state.polls = 0;

        surface.rt.update(|s, tx| {
            s.show_badge = true;
            tx.instant();
        });
        assert!(surface.rt.core().commit.dirty);

        surface.acquires = VecDeque::from([Acquire::Missed(miss)]);
        let missed = run_embed_frame(&mut surface);
        assert!(!missed.drew, "missed {miss:?} frame must not report drew");
        assert!(
            missed.animating,
            "post-step {miss:?} must keep animating so the committed non-animated UI presents on the next tick"
        );
        assert_eq!(
            surface.log.iter().filter(|e| e.as_str() == "step").count(),
            1,
            "post-step {miss:?} must enter with_driver only once (no covered_wake re-entry)"
        );
        assert_eq!(surface.rt.state.polls, 1, "post-step {miss:?} must not double-step poll");
        assert!(!surface.rt.core().commit.dirty);
        assert!(!surface.rt.core().stale());
        assert_eq!(surface.health, EmbedSurfaceHealth::Retrying { failures: 1 });

        let committed_instances = surface.rt.core().instances.len();
        assert!(committed_instances > initial_instances, "committed badge must emit instances");

        surface.acquires = VecDeque::from([Acquire::Ready(2)]);
        let presented = run_embed_frame(&mut surface);
        assert!(presented.drew && !presented.animating, "next Ready tick must present and settle");
        assert_eq!(surface.health, EmbedSurfaceHealth::Ready);
        assert_eq!(surface.presented_instances, vec![initial_instances, committed_instances]);

        // 2. Queued input key handler: single step_runtime() pass (initial poll + in-step handler
        //    follow-up poll = 2) with zero covered_wake re-entry on post-step miss.
        let mut key_surface = MockPreStepSurface::new(start);
        let key_initial = key_surface.settle_initial();
        key_surface.rt.state.polls = 0;

        key_surface.rt.key(KeyEvent::from(Key::Enter));
        assert!(key_surface.rt.core().has_pending_input());

        key_surface.acquires = VecDeque::from([Acquire::Missed(miss)]);
        let key_missed = run_embed_frame(&mut key_surface);
        assert!(!key_missed.drew && key_missed.animating);
        assert_eq!(
            key_surface.log.iter().filter(|e| e.as_str() == "step").count(),
            1,
            "post-step {miss:?} with queued input must enter with_driver only once"
        );
        assert_eq!(
            key_surface.rt.state.polls, 2,
            "single step runs initial poll + on_key follow-up poll, without a covered_wake 3rd poll"
        );
        assert_eq!(key_surface.health, EmbedSurfaceHealth::Retrying { failures: 1 });

        let key_committed = key_surface.rt.core().instances.len();
        assert!(key_committed > key_initial);

        key_surface.acquires = VecDeque::from([Acquire::Ready(2)]);
        let key_presented = run_embed_frame(&mut key_surface);
        assert!(key_presented.drew && !key_presented.animating);
        assert_eq!(key_surface.health, EmbedSurfaceHealth::Ready);
        assert_eq!(key_surface.presented_instances, vec![key_initial, key_committed]);
    }
}

#[test]
fn prestep_gave_up_falls_back_to_gate_draw_and_recovers_to_prestep() {
    let start = crate::time::now();
    let mut surface = MockPreStepSurface::new(start);
    let _ = surface.settle_initial();

    for i in 1..EMBED_MAX_LOST_RETRIES {
        surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
        let out = run_embed_frame(&mut surface);
        assert!(!out.drew && out.animating, "attempt {i} should keep ticking to retry");
        assert_eq!(surface.health, EmbedSurfaceHealth::Retrying { failures: i });
    }
    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let gave_up = run_embed_frame(&mut surface);
    assert!(!gave_up.drew && !gave_up.animating, "retry bound must transition to GaveUp");
    assert_eq!(surface.health, EmbedSurfaceHealth::GaveUp);

    // While GaveUp, a failed probe must fall back to Gate::Draw (acquire first, no step_runtime / FrameClock advance).
    let clock_before = surface.clock.last();
    let commits_before = surface.rt.core().stats.commits;
    surface.log.clear();
    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let probe_miss = run_embed_frame_at(&mut surface, Some(clock_before + FRAME_60HZ));
    assert!(!probe_miss.drew && !probe_miss.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::GaveUp);
    assert_eq!(surface.clock.last(), clock_before, "GaveUp probe must not advance FrameClock");
    assert_eq!(surface.rt.core().stats.commits, commits_before, "GaveUp probe must not commit layout/paint");
    let acq_pos = surface.log.iter().position(|e| e == "acquire:missed:Timeout").expect("acquire ran");
    let step_pos = surface.log.iter().position(|e| e == "step").expect("covered_wake ran");
    assert!(acq_pos < step_pos, "GaveUp must acquire before covered_wake, got {:?}", surface.log);

    // When a probe acquires Ready, Gate::Draw recovers health back to Ready.
    surface.log.clear();
    surface.acquires = VecDeque::from([Acquire::Ready(10)]);
    let recovered = run_embed_frame_at(&mut surface, Some(clock_before + FRAME_60HZ));
    assert!(recovered.drew && !recovered.animating);
    assert_eq!(surface.health, EmbedSurfaceHealth::Ready);
    assert!(surface.clock.last() > clock_before);
    let rec_acq = surface.log.iter().position(|e| e == "acquire:ok:10").expect("acquire ran");
    let rec_step = surface.log.iter().position(|e| e == "step").expect("step ran");
    assert!(rec_acq < rec_step, "recovery probe runs via Gate::Draw, got {:?}", surface.log);

    // Subsequent frame on the recovered Ready surface resumes Gate::PreStepped.
    surface.log.clear();
    surface.acquires = VecDeque::from([Acquire::Ready(11)]);
    let back = run_embed_frame(&mut surface);
    assert!(back.drew);
    assert_eq!(surface.log.first().map(String::as_str), Some("step"));
    let back_acq = surface.log.iter().position(|e| e == "acquire:ok:11").expect("acquire ran");
    assert!(back_acq > 0, "recovered Ready surface must step before acquire, got {:?}", surface.log);
}

#[test]
fn prestep_early_out_gates_skip_before_step_runtime_and_preserve_clock() {
    let start = crate::time::now();
    let mut surface = MockPreStepSurface::new(start);
    let _ = surface.settle_initial();
    let clock_before = surface.clock.last();
    let polls_before = surface.rt.state.polls;

    surface.rt.update(|s, tx| {
        s.show_badge = true;
        tx.instant();
    });
    assert!(surface.rt.core().commit.dirty);

    // Suspended surface exits at Gate::Skip without stepping or advancing FrameClock.
    surface.suspended = true;
    surface.log.clear();
    let skipped = run_embed_frame_at(&mut surface, Some(clock_before + FRAME_60HZ));
    assert_eq!(skipped, FrameSummary::default());
    assert!(surface.log.is_empty());
    assert_eq!(surface.rt.state.polls, polls_before);
    assert_eq!(surface.clock.last(), clock_before);
    assert!(surface.rt.core().commit.dirty, "suspended skip must preserve commit.dirty");

    // Zero-sized surface also exits at Gate::Skip before step_runtime().
    surface.suspended = false;
    surface.size = (0, 0);
    let zero_skipped = run_embed_frame_at(&mut surface, Some(clock_before + FRAME_60HZ));
    assert_eq!(zero_skipped, FrameSummary::default());
    assert!(surface.log.is_empty());
    assert_eq!(surface.rt.state.polls, polls_before);
    assert_eq!(surface.clock.last(), clock_before);
    assert!(surface.rt.core().commit.dirty, "zero-size skip must preserve commit.dirty");

    // Restoring non-zero size presents the preserved dirty commit cleanly.
    surface.size = (40, 20);
    surface.acquires = VecDeque::from([Acquire::Ready(2)]);
    let presented = run_embed_frame_at(&mut surface, Some(clock_before + FRAME_60HZ));
    assert!(presented.drew && !presented.animating);
    assert!(!surface.rt.core().commit.dirty);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prestep_cpu_us_excludes_acquire_wait_on_presented_and_missed_frames() {
    const WAIT: Duration = Duration::from_millis(35);
    let start = crate::time::now();
    let mut surface = MockPreStepSurface::new(start);
    let _ = surface.settle_initial();
    surface.acquire_delay = Some(WAIT);

    // 1. Presented frame excludes acquire() backpressure wait from cpu_us.
    surface.acquires = VecDeque::from([Acquire::Ready(2)]);
    let wall_start = crate::time::now();
    let presented = run_embed_frame(&mut surface);
    let wall_us = wall_start.elapsed().as_micros() as u64;
    assert!(presented.drew);
    assert!(surface.last_acquire_us >= WAIT.as_micros() as u64);
    assert!(
        presented.cpu_us <= wall_us.saturating_sub(surface.last_acquire_us) + 10,
        "presented cpu_us ({}) must exclude acquire wait ({}) from wall ({wall_us})",
        presented.cpu_us,
        surface.last_acquire_us,
    );

    // 2. Post-step missed frame also excludes acquire() wait from cpu_us.
    surface.last_acquire_us = 0;
    surface.acquires = VecDeque::from([Acquire::Missed(Missed::Timeout)]);
    let wall_start = crate::time::now();
    let missed = run_embed_frame(&mut surface);
    let wall_us = wall_start.elapsed().as_micros() as u64;
    assert!(!missed.drew && missed.animating);
    assert!(surface.last_acquire_us >= WAIT.as_micros() as u64);
    assert!(
        missed.cpu_us <= wall_us.saturating_sub(surface.last_acquire_us) + 10,
        "missed cpu_us ({}) must exclude acquire wait ({}) from wall ({wall_us})",
        missed.cpu_us,
        surface.last_acquire_us,
    );
}

#[test]
fn prestep_frame_scopes_embedded_stages_and_isolates_outer_observer() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::frame::stage::{FrameStage, StageBoundary, new_host_observability};
    use crate::{App, AppSpec};

    let start = crate::time::now();
    let mut surface = MockPreStepSurface::new(start);
    let inner_events: Rc<RefCell<Vec<(FrameStage, StageBoundary, Option<u64>)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let outer_events: Rc<RefCell<Vec<FrameStage>>> = Rc::new(RefCell::new(Vec::new()));
    let (in_cb, out_cb) = (Rc::clone(&inner_events), Rc::clone(&outer_events));
    let mut inner_app = App::new(AppSpec::new("embed-inner", (40.0, 20.0), || (), |_, _| el()))
        .on_frame_stage(move |e| in_cb.borrow_mut().push((e.stage(), e.boundary(), e.seq())));
    let mut outer_app = App::new(AppSpec::new("embed-outer", (40.0, 20.0), || (), |_, _| el()))
        .on_frame_stage(move |e| out_cb.borrow_mut().push(e.stage()));
    surface.observability = new_host_observability(inner_app.observability.take(), Some("embed"));
    let outer_obs = new_host_observability(outer_app.observability.take(), Some("outer"));

    {
        let _outer = outer_obs.scope_stages(Some(77));
        assert!(run_embed_frame(&mut surface).drew);
    }
    assert!(outer_events.borrow().is_empty(), "embedded stages must never leak into an outer window");
    let top: Vec<_> = inner_events
        .borrow()
        .iter()
        .copied()
        .filter(|(s, _, _)| matches!(s, FrameStage::Runtime | FrameStage::Acquire))
        .collect();
    assert_eq!(
        top,
        [
            (FrameStage::Runtime, StageBoundary::Begin, Some(0)),
            (FrameStage::Runtime, StageBoundary::End, Some(0)),
            (FrameStage::Acquire, StageBoundary::Begin, Some(0)),
            (FrameStage::Acquire, StageBoundary::End, Some(0)),
        ]
    );
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn android_preacquire_skips_unchanged_action_down_and_subslop_without_reporting_adpf() {
    use crate::platform::android::perf_hint::{PerfHintAction, PerfHintTracker};
    use crate::window::{Presented, PresentedSurface};
    use crate::{ScrollSpec, TouchPhase, col};

    struct SkipState {
        highlight: bool,
    }

    struct MockAndroidSkipSurface {
        rt: Runtime<SkipState>,
        clock: FrameClock,
        health: EmbedSurfaceHealth,
        surface_presented: bool,
        presented: Option<Presented>,
        config: rune_gpu::SurfaceConfiguration,
        acquires: u32,
        renders: u32,
        presents: u32,
    }

    impl MockAndroidSkipSurface {
        fn new(start: Instant) -> Self {
            fn view(s: &SkipState, _: &mut Cx<SkipState>) -> El {
                let bg = if s.highlight { oklch(0.65, 0.18, 250.0) } else { oklch(0.25, 0.02, 250.0) };
                col()
                    .key("list")
                    .size(360.0, 640.0)
                    .fill(bg)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..30).map(|i| {
                        let item_bg = if i % 2 == 0 {
                            oklch(0.32, 0.03, 250.0)
                        } else {
                            oklch(0.28, 0.02, 250.0)
                        };
                        el().key(format!("item-{i}")).w_full().h(48.0).fill(item_bg)
                    }))
            }
            let mut rt = Runtime::new(SkipState { highlight: false }, view, (360.0, 640.0), Env::new(true, 2.0));
            rt.set_system_reduced_motion(true);
            rt.set_touch_controls(true);
            rt.wall_start = Some(start);
            rt.set_srgb_blend(true);
            Self {
                rt,
                clock: FrameClock::new(start),
                health: EmbedSurfaceHealth::default(),
                surface_presented: false,
                presented: None,
                config: rune_gpu::SurfaceConfiguration {
                    usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
                    format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
                    width: 720,
                    height: 1280,
                    present_mode: rune_gpu::PresentMode::Mailbox,
                    desired_maximum_frame_latency: 2,
                    alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
                    view_formats: vec![],
                    color_space: Default::default(),
                },
                acquires: 0,
                renders: 0,
                presents: 0,
            }
        }
    }

    impl EmbedSurface for MockAndroidSkipSurface {
        type Drawable = u32;
        type Prepared = u32;

        fn suspended(&self) -> bool { false }
        fn steps_before_acquire(&self) -> bool { self.surface_presented }
        fn skips_unchanged_before_acquire(&self) -> bool { self.surface_presented }
        fn is_unchanged(&mut self, info: &StepInfo) -> bool {
            crate::platform::android::surface::android_frame_is_unchanged(
                self.surface_presented,
                false,
                false,
                info.animating,
                false,
                false,
                self.presented.as_ref(),
                self.rt.core(),
                &self.config,
                PresentedSurface::default(),
            )
        }
        fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.health }
        fn renderer_srgb_blend(&self) -> bool { true }
        fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
        fn reblend(&mut self) -> bool { true }
        fn acquire(&mut self) -> Acquire<u32> {
            self.acquires += 1;
            Acquire::Ready(self.acquires)
        }
        fn prepare(&mut self, drawable: u32) -> u32 { drawable }
        fn compositor_animating(&self) -> bool { false }
        fn render(&mut self, _prepared: &mut u32, _dt: f64, _update_ms: f64) -> bool {
            self.renders += 1;
            false
        }
        fn submit_and_present(&mut self, _prepared: u32) -> Instant {
            self.presents += 1;
            self.surface_presented = true;
            Presented::record_surface(
                &mut self.presented,
                self.rt.core(),
                &self.config,
                PresentedSurface::default(),
                false,
            );
            crate::time::now()
        }
        fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
            (&mut self.clock, self.rt.core_mut())
        }
        fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
            let (rt, mut app) = self.rt.split_mut();
            f(&mut self.clock, rt, &mut app)
        }
    }

    let t0 = crate::time::now();
    let mut surface = MockAndroidSkipSurface::new(t0);
    let mut perf = PerfHintTracker::new();

    // 1. First frame (surface_presented == false): acquires, draws, presents, and reports to ADPF.
    let f1 = run_embed_frame_at(&mut surface, Some(t0));
    assert!(f1.drew, "first frame before presented must draw");
    assert_eq!((surface.acquires, surface.renders, surface.presents), (1, 1, 1));
    let f1_fx: Vec<_> = perf
        .on_frame_complete(t0, f1.drew, 101, Some(202), 1_000_000, 5_000_000, 0, 1_000_000, None, &[])
        .into_iter()
        .collect();
    assert!(f1_fx.iter().any(|a| matches!(a, PerfHintAction::ReportWorkDuration(_))));

    // 2. Idle > 500 ms, then ACTION_DOWN lands on the scroll list with zero visual change:
    //    ADPF gets NotifyWorkloadIncrease, pre-acquire stepping skips swapchain acquire + render,
    //    and on_frame_complete is skipped so no 1-2 ms sample poisons PowerHAL.
    let t_down = t0 + Duration::from_secs(2);
    let wake_fx: Vec<_> = perf.on_gesture_wake(t_down, 101, Some(202)).into_iter().collect();
    assert_eq!(wake_fx, vec![PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true }]);
    let was_gesture = surface.rt.core().touch_gesture_active();
    surface.rt.touch(1, TouchPhase::Started, 180.0, 320.0, 2.000);
    assert!(!was_gesture && !surface.rt.core().touch_gesture_active());
    let f_down = run_embed_frame_at(&mut surface, Some(t_down + Duration::from_millis(4)));
    assert!(!f_down.drew, "unchanged ACTION_DOWN must skip swapchain acquire & present");
    assert_eq!((surface.acquires, surface.renders, surface.presents), (1, 1, 1));
    assert!(
        perf.on_frame_complete(t_down + Duration::from_millis(5), f_down.drew, 101, Some(202), 2_000_000, 1_200_000, 0, 0, None, &[])
            .is_empty(),
        "skipped unchanged frame must not report a short duration to ADPF"
    );

    // 3. Sub-slop ACTION_MOVE (3 dp): still unchanged -> still zero acquire/render/ADPF report.
    let t_sub = t_down + Duration::from_millis(16);
    surface.rt.touch(1, TouchPhase::Moved, 180.0, 317.0, 2.016);
    assert!(!surface.rt.core().touch_gesture_active());
    let f_sub = run_embed_frame_at(&mut surface, Some(t_sub));
    assert!(!f_sub.drew, "sub-slop unchanged move must skip swapchain acquire & present");
    assert_eq!((surface.acquires, surface.renders, surface.presents), (1, 1, 1));

    // 4. Crossing touch slop into active pan: triggers on_gesture_start (NOT locked out by ACTION_DOWN),
    //    visually scrolls the list, acquires, draws, and reports duration to ADPF.
    let t_pan = t_down + Duration::from_millis(32);
    let pre_pan = surface.rt.core().touch_gesture_active();
    surface.rt.touch(1, TouchPhase::Moved, 180.0, 290.0, 2.032);
    assert!(!pre_pan && surface.rt.core().touch_gesture_active());
    let pan_fx: Vec<_> = perf.on_gesture_start(t_pan, 101, Some(202)).into_iter().collect();
    assert_eq!(pan_fx, vec![PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true }]);
    let f_pan = run_embed_frame_at(&mut surface, Some(t_pan + Duration::from_millis(2)));
    assert!(f_pan.drew, "real pan frame with visual scroll delta must acquire and draw");
    assert_eq!((surface.acquires, surface.renders, surface.presents), (2, 2, 2));
    let pan_done_fx: Vec<_> = perf
        .on_frame_complete(t_pan + Duration::from_millis(6), f_pan.drew, 101, Some(202), 3_000_000, 4_000_000, 0, 1_000_000, None, &[])
        .into_iter()
        .collect();
    assert!(pan_done_fx.iter().any(|a| matches!(a, PerfHintAction::ReportWorkDuration(_))));

    // 5. Any visual state change (or pending capture) still draws normally after presented == true.
    surface.rt.update(|s, _| s.highlight = true);
    let f_vis = run_embed_frame_at(&mut surface, Some(t_pan + Duration::from_millis(16)));
    assert!(f_vis.drew, "visual state change must acquire and draw");
    assert_eq!((surface.acquires, surface.renders, surface.presents), (3, 3, 3));
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn android_frame_is_unchanged_rejects_animating_repaints_async_shaders_and_captures() {
    use crate::platform::android::surface::android_frame_is_unchanged;
    use crate::window::{Presented, PresentedSurface};

    let t0 = crate::time::now();
    let mut rt = Runtime::new(
        false,
        |alt: &bool, _: &mut Cx<bool>| {
            let fill = if *alt { oklch(0.7, 0.16, 140.0) } else { oklch(0.3, 0.04, 240.0) };
            el().key("card").size(120.0, 80.0).fill(fill)
        },
        (120.0, 80.0),
        Env::new(true, 2.0),
    );
    rt.wall_start = Some(t0);
    rt.frame(0.0);
    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
        width: 240,
        height: 160,
        present_mode: rune_gpu::PresentMode::Mailbox,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let ps = PresentedSurface::default();
    let mut presented = None;
    Presented::record_surface(&mut presented, rt.core(), &cfg, ps, false);

    // Baseline resting identical frame (including idle compositor with compositor_active == false) skips cleanly.
    assert!(android_frame_is_unchanged(true, false, false, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));

    // Must never skip when surface is unpresented, compositor is active, GPU is lost, animating, or async shaders pending/settled.
    assert!(!android_frame_is_unchanged(false, false, false, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));
    assert!(!android_frame_is_unchanged(true, true, false, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));
    assert!(!android_frame_is_unchanged(true, false, true, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));
    assert!(!android_frame_is_unchanged(true, false, false, true, false, false, presented.as_ref(), rt.core(), &cfg, ps));
    assert!(!android_frame_is_unchanged(true, false, false, false, true, false, presented.as_ref(), rt.core(), &cfg, ps));
    assert!(!android_frame_is_unchanged(true, false, false, false, false, true, presented.as_ref(), rt.core(), &cfg, ps));

    // Pending frame capture must never skip.
    rt.update(|_, tx| tx.capture_frame(|_: &mut bool, _, _| {}));
    assert!(!android_frame_is_unchanged(true, false, false, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));
    let _ = rt.core_mut().take_frame_captures();
    rt.frame(0.0);
    assert!(android_frame_is_unchanged(true, false, false, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));

    // Real visual repaint (paint_count + instance fill change) must never skip.
    let paints_before = rt.core().paint_count();
    rt.update(|alt, _| *alt = true);
    assert!(!android_frame_is_unchanged(true, false, false, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));
    rt.frame(0.0);
    assert!(rt.core().paint_count() > paints_before);
    assert!(!android_frame_is_unchanged(true, false, false, false, false, false, presented.as_ref(), rt.core(), &cfg, ps));
}

#[test]
fn slow_frame_preserves_frame_clock_wake_span_for_ios_120hz_pause_decision() {
    use crate::machine::Attempt;
    use crate::platform::ios::machine::{self, Effect, Event, LinkState, State};

    let start = crate::time::now();
    let mut surface = MockPreStepSurface::new(start);
    surface.rt.core_mut().frame.set_test_clock(crate::ManualClock::new(60.0));
    surface.rt.core_mut().frame.test_clock_mut().unwrap().seek(1.0);
    surface.rt.state.wake_span_secs = Some(1.0 / 30.0);
    surface.present_advance_secs = 0.020;
    surface.acquires = VecDeque::from([Acquire::Ready(1)]);

    let summary = run_embed_frame_at(&mut surface, Some(start + FRAME_60HZ));
    assert!(summary.drew && !summary.animating);

    let expected_span = 1.0 / 30.0;
    let expected_remaining = expected_span - 0.020;
    let wake_from_clock = summary
        .wake_from_clock_secs
        .expect("wake_from_clock_secs must record full 30 Hz span from frame clock");
    let wake_after = summary
        .wake_after_secs
        .expect("wake_after_secs must reflect remaining wall time after 20 ms render/present");
    assert!((wake_from_clock - expected_span).abs() < 1e-6, "got wake_from_clock={wake_from_clock}");
    assert!((wake_after - expected_remaining).abs() < 1e-6, "got wake_after={wake_after}");

    // Feed the summary into iOS's 120 Hz ProMotion state machine: it must compare the 33.3 ms
    // frame-clock span against the 120 Hz threshold (~10.42 ms), stop CADisplayLink, and arm the
    // wake timer for the remaining post-frame delay (~13.33 ms).
    let p120 = 1.0 / 120.0;
    let mut ios = State::default();
    let _ = machine::step(
        &mut ios,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    let _ = machine::step(
        &mut ios,
        Event::DisplayLinkTick {
            target_timestamp: Some(100.0 + p120),
            refresh_period_secs: Some(p120),
        },
    );
    let fx: Vec<Effect> = machine::step(
        &mut ios,
        Event::FrameDone {
            animating: summary.animating,
            wake_after_secs: summary.wake_after_secs,
            wake_from_clock_secs: summary.wake_from_clock_secs,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(ios.link, LinkState::Stopped);
    match fx.as_slice() {
        [Effect::StopDisplayLink, Effect::ScheduleWakeAfter { attempt: Attempt(1), secs }] => {
            assert!((*secs - expected_remaining).abs() < 1e-6, "expected ~{expected_remaining}, got {secs}");
        }
        other => panic!("expected StopDisplayLink + ScheduleWakeAfter, got {other:?}"),
    }
}
