use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::frame::clock::FrameClock;
use crate::{Cx, El, Env, Runtime, el};

struct TrackedDrawable {
    id: u32,
    log: Rc<RefCell<Vec<String>>>,
    consumed: bool,
}

impl Drop for TrackedDrawable {
    fn drop(&mut self) {
        if !self.consumed {
            self.log.borrow_mut().push(format!("drop_drawable:{}", self.id));
        }
    }
}

struct FakeHost {
    rt: Runtime<u32>,
    clock: Option<FrameClock>,
    log: Rc<RefCell<Vec<String>>>,
    gate: Gate,
    pre_reblend_needed: bool,
    pre_reblend_ok: bool,
    quiet_unchanged: bool,
    acquires: VecDeque<Result<(), Missed>>,
    next_drawable: u32,
    first_frame: bool,
    step_at: Instant,
    submit_at: Instant,
    presents_at: Option<Instant>,
    post_checks: VecDeque<PostStepCheck>,
    reacquire_ok: VecDeque<bool>,
    prepare_abort: bool,
    compositor_animating: bool,
    settled_info: Option<StepInfo>,
}

impl FakeHost {
    fn new(start: Instant) -> Self {
        fn view(w: &u32, _: &mut Cx<u32>) -> El {
            el().child(el().key("box").size(*w as f32 + 12.0, 8.0))
        }
        let mut rt = Runtime::new(0u32, view, (300.0, 40.0), Env::default());
        rt.set_system_reduced_motion(false);
        rt.wall_start = Some(start);
        Self {
            rt,
            clock: Some(FrameClock::new(start)),
            log: Rc::new(RefCell::new(Vec::new())),
            gate: Gate::Draw,
            pre_reblend_needed: false,
            pre_reblend_ok: true,
            quiet_unchanged: false,
            acquires: VecDeque::from([Ok(())]),
            next_drawable: 1,
            first_frame: false,
            step_at: start,
            submit_at: start,
            presents_at: None,
            post_checks: VecDeque::new(),
            reacquire_ok: VecDeque::new(),
            prepare_abort: false,
            compositor_animating: false,
            settled_info: None,
        }
    }

    fn record(&self, item: impl Into<String>) {
        self.log.borrow_mut().push(item.into());
    }

    fn events(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
}

impl FrameHost for FakeHost {
    type Drawable = TrackedDrawable;
    type Prepared = u32;

    fn gate(&mut self) -> Gate {
        self.record(format!("gate:{:?}", self.gate.kind()));
        self.gate
    }

    fn before_acquire(&mut self) {
        self.record("before_acquire");
    }

    fn needs_reblend(&self) -> bool {
        self.record(format!("needs_reblend:{}", self.pre_reblend_needed));
        self.pre_reblend_needed
    }

    fn reblend(&mut self) -> bool {
        self.record(format!("reblend:{}", self.pre_reblend_ok));
        self.pre_reblend_ok
    }

    fn step_quiet(&mut self) -> StepInfo {
        self.record("step_quiet");
        let (core, mut app) = self.rt.split_mut();
        let (animating, dt) = self.clock.as_mut().unwrap().advance_core(core, &mut app, self.step_at, false);
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: self.presents_at }
    }

    fn is_unchanged(&mut self, _info: &StepInfo) -> bool {
        self.record(format!("is_unchanged:{}", self.quiet_unchanged));
        self.quiet_unchanged
    }

    fn on_unchanged(&mut self, _info: &StepInfo) {
        self.record("on_unchanged");
    }

    fn on_quiet_will_draw(&mut self) {
        self.record("on_quiet_will_draw");
    }

    fn acquire(&mut self) -> Acquire<Self::Drawable> {
        match self.acquires.pop_front().unwrap_or(Ok(())) {
            Ok(()) => {
                let id = self.next_drawable;
                self.next_drawable += 1;
                self.record(format!("acquire:ok:{id}"));
                Acquire::Ready(TrackedDrawable { id, log: self.log.clone(), consumed: false })
            }
            Err(missed) => {
                self.record(format!("acquire:missed:{missed:?}"));
                Acquire::Missed(missed)
            }
        }
    }

    fn step_runtime(&mut self) -> StepInfo {
        self.record("step_runtime");
        let (core, mut app) = self.rt.split_mut();
        let (animating, dt) = if self.first_frame {
            if let Some(clock) = self.clock.as_mut() {
                clock.hold(self.step_at);
            }
            (core.frame(&mut app, 0.0), 0.0)
        } else if let Some(clock) = self.clock.as_mut() {
            clock.advance_core(core, &mut app, self.step_at, self.compositor_animating)
        } else {
            (core.frame(&mut app, 1.0 / 60.0), 1.0 / 60.0)
        };
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.5, presents_at: self.presents_at }
    }

    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        let check = self.post_checks.pop_front().unwrap_or(PostStepCheck::Keep);
        self.record(format!("post_step_check:{check:?}"));
        check
    }

    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        let ok = self.reacquire_ok.pop_front().unwrap_or(true);
        self.record(format!("prepare_reacquire:{reason:?}:{ok}"));
        ok
    }

    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        self.record(format!("on_missed:{missed:?}:stepped={stepped}"));
    }

    fn sync_after_step(&mut self, _info: &mut StepInfo) {
        self.record("sync_after_step");
    }

    fn prepare_render(&mut self, mut drawable: Self::Drawable, _info: &mut StepInfo) -> RenderPrep<Self::Prepared> {
        let id = drawable.id;
        drawable.consumed = true;
        if self.prepare_abort {
            self.record(format!("prepare_render:abort:{id}"));
            RenderPrep::Abort
        } else {
            self.record(format!("prepare_render:ok:{id}"));
            RenderPrep::Ready(id)
        }
    }

    fn render(&mut self, prepared: &mut Self::Prepared, _info: &StepInfo) -> bool {
        self.record(format!("render:{prepared}:comp={}", self.compositor_animating));
        self.compositor_animating
    }

    fn submit_and_present(&mut self, prepared: Self::Prepared, _info: &StepInfo) -> Instant {
        self.record(format!("submit_and_present:{prepared}"));
        self.submit_at
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        self.record("present_targets");
        (self.clock.as_mut(), self.rt.core_mut())
    }

    fn settle(&mut self, _submitted: Instant, info: &StepInfo) {
        self.settled_info = Some(*info);
        self.record(format!("settle:rt_anim={}:anim={}", info.runtime_animating, info.animating));
    }
}

#[test]
fn normal_frame_follows_canonical_order() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    assert_eq!(run(&mut host), Outcome::Presented);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:false",
            "acquire:ok:1",
            "step_runtime",
            "post_step_check:Keep",
            "sync_after_step",
            "prepare_render:ok:1",
            "render:1:comp=false",
            "submit_and_present:1",
            "present_targets",
            "settle:rt_anim=false:anim=false",
        ]
    );
}

#[test]
fn hidden_or_occluded_gate_skips_without_touching_surface() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.gate = Gate::Skip;
    assert_eq!(run(&mut host), Outcome::Skipped);
    assert_eq!(host.events(), ["gate:Skip"]);
}

#[test]
fn missed_drawable_before_step_reports_stepped_false() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.acquires = VecDeque::from([Err(Missed::Timeout)]);
    assert_eq!(run(&mut host), Outcome::Missed);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:false",
            "acquire:missed:Timeout",
            "on_missed:Timeout:stepped=false",
        ]
    );
}

#[test]
fn pre_reblend_failure_reports_unconfigured_with_stepped_false() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.pre_reblend_needed = true;
    host.pre_reblend_ok = false;
    assert_eq!(run(&mut host), Outcome::Missed);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:true",
            "reblend:false",
            "on_missed:Unconfigured:stepped=false",
        ]
    );
}

#[test]
fn resize_runs_before_reblend_and_acquire() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.pre_reblend_needed = true;
    assert_eq!(run(&mut host), Outcome::Presented);
    let events = host.events();
    let pos = |prefix: &str| events.iter().position(|e| e.starts_with(prefix)).unwrap();
    assert!(pos("before_acquire") < pos("reblend:"), "frame move must run before reblend: {events:?}");
    assert!(pos("reblend:") < pos("acquire:"), "reblend must run before acquire: {events:?}");
    assert!(pos("acquire:") < pos("step_runtime"), "acquire must run before step: {events:?}");
}

#[test]
fn quiet_timer_frame_unchanged_never_acquires_or_presents() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.gate = Gate::QuietTimer;
    host.quiet_unchanged = true;
    assert_eq!(run(&mut host), Outcome::Unchanged);
    assert_eq!(
        host.events(),
        [
            "gate:QuietTimer",
            "step_quiet",
            "is_unchanged:true",
            "on_unchanged",
        ]
    );
}

#[test]
fn quiet_timer_frame_changed_draws_without_stepping_twice() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.gate = Gate::QuietTimer;
    host.quiet_unchanged = false;
    assert_eq!(run(&mut host), Outcome::Presented);
    assert_eq!(
        host.events(),
        [
            "gate:QuietTimer",
            "step_quiet",
            "is_unchanged:false",
            "on_quiet_will_draw",
            "acquire:ok:1",
            "post_step_check:Keep",
            "sync_after_step",
            "prepare_render:ok:1",
            "render:1:comp=false",
            "submit_and_present:1",
            "present_targets",
            "settle:rt_anim=false:anim=false",
        ]
    );
}

#[test]
fn quiet_timer_frame_that_misses_acquire_reports_stepped_true() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.gate = Gate::QuietTimer;
    host.quiet_unchanged = false;
    host.acquires = VecDeque::from([Err(Missed::Occluded)]);
    assert_eq!(run(&mut host), Outcome::Missed);
    assert_eq!(
        host.events(),
        [
            "gate:QuietTimer",
            "step_quiet",
            "is_unchanged:false",
            "on_quiet_will_draw",
            "acquire:missed:Occluded",
            "on_missed:Occluded:stepped=true",
        ]
    );
}

#[test]
fn post_step_materials_and_reblend_drop_drawable_before_reacquiring() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.acquires = VecDeque::from([Ok(()), Ok(()), Ok(())]);
    host.post_checks = VecDeque::from([
        PostStepCheck::Reacquire(ReacquireReason::NativeMaterials),
        PostStepCheck::Reacquire(ReacquireReason::Reblend),
        PostStepCheck::Keep,
    ]);
    assert_eq!(run(&mut host), Outcome::Presented);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:false",
            "acquire:ok:1",
            "step_runtime",
            "post_step_check:Reacquire(NativeMaterials)",
            "drop_drawable:1",
            "prepare_reacquire:NativeMaterials:true",
            "acquire:ok:2",
            "post_step_check:Reacquire(Reblend)",
            "drop_drawable:2",
            "prepare_reacquire:Reblend:true",
            "acquire:ok:3",
            "post_step_check:Keep",
            "sync_after_step",
            "prepare_render:ok:3",
            "render:3:comp=false",
            "submit_and_present:3",
            "present_targets",
            "settle:rt_anim=false:anim=false",
        ]
    );
}

#[test]
fn post_step_reblend_failure_drops_drawable_and_misses_with_stepped_true() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.post_checks = VecDeque::from([PostStepCheck::Reacquire(ReacquireReason::Reblend)]);
    host.reacquire_ok = VecDeque::from([false]);
    assert_eq!(run(&mut host), Outcome::Missed);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:false",
            "acquire:ok:1",
            "step_runtime",
            "post_step_check:Reacquire(Reblend)",
            "drop_drawable:1",
            "prepare_reacquire:Reblend:false",
            "on_missed:Unconfigured:stepped=true",
        ]
    );
}

#[test]
fn first_frame_and_compositor_preserve_runtime_and_compositor_animating() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.first_frame = true;
    host.compositor_animating = true;
    assert_eq!(run(&mut host), Outcome::Presented);
    let info = host.settled_info.unwrap();
    assert!(!info.runtime_animating, "runtime itself is at rest on first frame");
    assert!(info.animating, "compositor animating must be OR'd before settle");
    assert_eq!(info.dt, 0.0, "first frame holds clock at dt 0");
}

#[test]
fn presented_records_clock_overrun_so_new_motion_does_not_jump() {
    let start = crate::time::now();
    let frame = Duration::from_micros(16_667);
    let overrun = Duration::from_millis(50);
    let mut host = FakeHost::new(start);

    // Frame 0: settle initial layout.
    host.step_at = start;
    host.submit_at = start;
    assert_eq!(run(&mut host), Outcome::Presented);

    // Frame 1: start a spring on an overrunning frame.
    host.rt.update(|w, _| *w = 200);
    let f1 = start + frame;
    host.step_at = f1;
    host.submit_at = f1 + overrun;
    assert_eq!(run(&mut host), Outcome::Presented);
    let w1 = host.rt.presented("box").unwrap().0[2];

    // Frame 2: one frame after presentation finished; overrun was delayed by host_step::run.
    let f2 = f1 + overrun + frame;
    host.step_at = f2;
    host.submit_at = f2;
    assert_eq!(run(&mut host), Outcome::Presented);
    let w2 = host.rt.presented("box").unwrap().0[2];

    // Compare with a reference without overrun delay: delayed frame moves much less than 66 ms.
    let mut plain_clock = FrameClock::new(start);
    let mut plain = Runtime::new(0u32, |w: &u32, _: &mut Cx<u32>| el().child(el().key("box").size(*w as f32 + 12.0, 8.0)), (300.0, 40.0), Env::default());
    plain.set_system_reduced_motion(false);
    plain.wall_start = Some(start);
    plain_clock.advance(&mut plain, start, false);
    plain.update(|w, _| *w = 200);
    plain_clock.advance(&mut plain, f1, false);
    plain_clock.advance(&mut plain, f2, false);
    let plain_w2 = plain.presented("box").unwrap().0[2];

    assert!(w2 > w1, "spring advanced on frame 2: w1={w1}, w2={w2}");
    assert!(plain_w2 - w2 > 5.0, "host_step::run must call clock.presented_core to delay overrun: w2={w2}, undelayed={plain_w2}");
}

#[test]
fn pre_stepped_path_reblends_acquires_renders_and_records_presented() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.clock = None;
    host.pre_reblend_needed = true;
    host.gate = Gate::PreStepped(StepInfo {
        runtime_animating: false,
        animating: false,
        dt: 1.0 / 60.0,
        update_ms: 0.4,
        presents_at: None,
    });
    assert_eq!(run(&mut host), Outcome::Presented);
    assert_eq!(
        host.events(),
        [
            "gate:PreStepped",
            "needs_reblend:true",
            "reblend:true",
            "acquire:ok:1",
            "post_step_check:Keep",
            "sync_after_step",
            "prepare_render:ok:1",
            "render:1:comp=false",
            "submit_and_present:1",
            "present_targets",
            "settle:rt_anim=false:anim=false",
        ]
    );
}

#[test]
fn prepare_abort_stops_before_render_or_present() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.prepare_abort = true;
    assert_eq!(run(&mut host), Outcome::Aborted);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:false",
            "acquire:ok:1",
            "step_runtime",
            "post_step_check:Keep",
            "sync_after_step",
            "prepare_render:abort:1",
        ]
    );
}

#[test]
fn post_step_forced_miss_drops_drawable_and_reports_stepped_true() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.post_checks = VecDeque::from([PostStepCheck::Missed(Missed::Timeout)]);
    assert_eq!(run(&mut host), Outcome::Missed);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:false",
            "acquire:ok:1",
            "step_runtime",
            "post_step_check:Missed(Timeout)",
            "drop_drawable:1",
            "on_missed:Timeout:stepped=true",
        ]
    );
}

#[test]
fn post_step_reacquire_miss_reports_stepped_true() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.acquires = VecDeque::from([Ok(()), Err(Missed::Outdated)]);
    host.post_checks = VecDeque::from([PostStepCheck::Reacquire(ReacquireReason::Reblend)]);
    assert_eq!(run(&mut host), Outcome::Missed);
    assert_eq!(
        host.events(),
        [
            "gate:Draw",
            "before_acquire",
            "needs_reblend:false",
            "acquire:ok:1",
            "step_runtime",
            "post_step_check:Reacquire(Reblend)",
            "drop_drawable:1",
            "prepare_reacquire:Reblend:true",
            "acquire:missed:Outdated",
            "on_missed:Outdated:stepped=true",
        ]
    );
}

#[test]
fn post_step_reacquire_is_capped_at_max_passes() {
    let mut phase = Phase::PostStepChecking { reacquired: MAX_POST_STEP_REACQUIRES };
    let effects = step(&mut phase, Event::PostStepReacquire(ReacquireReason::Reblend));
    assert_eq!(phase, Phase::Syncing);
    assert_eq!(effects, Effects::one(Effect::Sync));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn post_step_surface_usage_upgrade_presents_even_after_other_reacquires() {
    let start = crate::time::now();
    let mut host = FakeHost::new(start);
    host.acquires = VecDeque::from([Ok(()), Ok(()), Ok(()), Ok(()), Ok(())]);
    host.post_checks = VecDeque::from([
        PostStepCheck::Reacquire(ReacquireReason::ContentResize),
        PostStepCheck::Reacquire(ReacquireReason::NativeMaterials),
        PostStepCheck::Reacquire(ReacquireReason::Reblend),
        PostStepCheck::Reacquire(ReacquireReason::SurfaceUsage),
        PostStepCheck::Keep,
    ]);
    assert_eq!(run(&mut host), Outcome::Presented);
    let log = host.events();
    assert!(log.iter().any(|e| e == "prepare_reacquire:SurfaceUsage:true"));
    assert!(log.iter().any(|e| e == "submit_and_present:5"));
    assert_eq!(log.iter().filter(|e| e.starts_with("drop_drawable:")).count(), 4);
}

#[test]
fn post_step_hold_drops_drawable_and_skips_without_missing() {
    let mut host = FakeHost::new(crate::time::now());
    host.gate = Gate::Draw;
    host.acquires = VecDeque::from([Ok(())]);
    host.post_checks = VecDeque::from([PostStepCheck::Hold]);
    assert_eq!(run(&mut host), Outcome::Skipped);
    let log = host.log.borrow();
    assert!(log.iter().any(|s| s == "drop_drawable:1"));
    assert!(!log.iter().any(|s| s.starts_with("on_missed:")));
    assert!(!log.iter().any(|s| s == "submit_and_present"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn encoder_poll_order_matches_backend_and_vendor() {
    for vendor in [0x10de_u32, 0x1002, 0x8086, 0x1414, 0] {
        assert_eq!(encoder_poll_order(rune_gpu::Backend::Vulkan, vendor, false), EncoderPoll::AfterCreate);
        assert_eq!(encoder_poll_order(rune_gpu::Backend::Vulkan, vendor, true), EncoderPoll::Skip);
        assert_eq!(
            encoder_poll_order(rune_gpu::Backend::Dx12, vendor, false),
            EncoderPoll::BeforeCreate,
            "D3D12 vendor 0x{vendor:04x} must poll before encoder creation"
        );
        assert_eq!(encoder_poll_order(rune_gpu::Backend::Dx12, vendor, true), EncoderPoll::Skip);
    }

    for backend in [
        rune_gpu::Backend::Metal,
        rune_gpu::Backend::Gl,
        rune_gpu::Backend::BrowserWebGpu,
        rune_gpu::Backend::Noop,
    ] {
        assert_eq!(encoder_poll_order(backend, 0x10de, false), EncoderPoll::Skip, "{backend:?} must skip poll");
        assert_eq!(encoder_poll_order(backend, 0x10de, true), EncoderPoll::Skip, "lost {backend:?} must skip poll");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn create_frame_encoder_poll_ordering_and_skip_cases() {
    let events = RefCell::new(Vec::new());
    let encoder = create_frame_encoder_with(
        rune_gpu::Backend::Vulkan,
        0x10de,
        false,
        || { events.borrow_mut().push("create"); 7u32 },
        || { events.borrow_mut().push("poll"); Ok(rune_gpu::PollStatus::QueueEmpty) },
        || events.borrow_mut().push("mark_lost"),
    );
    assert_eq!(encoder, 7);
    assert_eq!(*events.borrow(), vec!["create", "poll"], "Vulkan poll must run strictly after encoder creation");

    for vendor in [0x10de_u32, 0x8086] {
        events.borrow_mut().clear();
        let dx_enc = create_frame_encoder_with(
            rune_gpu::Backend::Dx12,
            vendor,
            false,
            || { events.borrow_mut().push("create"); 9u32 },
            || { events.borrow_mut().push("poll"); Ok(rune_gpu::PollStatus::QueueEmpty) },
            || events.borrow_mut().push("mark_lost"),
        );
        assert_eq!(dx_enc, 9);
        assert_eq!(
            *events.borrow(),
            vec!["poll", "create"],
            "D3D12 vendor 0x{vendor:04x} poll must run before encoder creation"
        );

        events.borrow_mut().clear();
        create_frame_encoder_with(
            rune_gpu::Backend::Dx12,
            vendor,
            false,
            || events.borrow_mut().push("create"),
            || { events.borrow_mut().push("poll"); Err(rune_gpu::health::PollFailed::Lost) },
            || events.borrow_mut().push("mark_lost"),
        );
        assert_eq!(*events.borrow(), vec!["poll", "mark_lost", "create"]);
    }

    events.borrow_mut().clear();
    create_frame_encoder_with(
        rune_gpu::Backend::Vulkan,
        0x10de,
        false,
        || events.borrow_mut().push("create"),
        || { events.borrow_mut().push("poll"); Err(rune_gpu::health::PollFailed::Lost) },
        || events.borrow_mut().push("mark_lost"),
    );
    assert_eq!(*events.borrow(), vec!["create", "poll", "mark_lost"]);

    for (backend, vendor, lost) in [
        (rune_gpu::Backend::Vulkan, 0x10de, true),
        (rune_gpu::Backend::Dx12, 0x10de, true),
        (rune_gpu::Backend::Dx12, 0x8086, true),
        (rune_gpu::Backend::Metal, 0x106b, false),
        (rune_gpu::Backend::Gl, 0x10de, false),
        (rune_gpu::Backend::Noop, 0, false),
    ] {
        events.borrow_mut().clear();
        create_frame_encoder_with(
            backend,
            vendor,
            lost,
            || events.borrow_mut().push("create"),
            || { events.borrow_mut().push("poll"); Ok(rune_gpu::PollStatus::QueueEmpty) },
            || events.borrow_mut().push("mark_lost"),
        );
        assert_eq!(*events.borrow(), vec!["create"], "{backend:?} vendor=0x{vendor:04x} lost={lost} must skip poll");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn intel_dx12_polls_before_create_on_every_frame_and_retires_submissions() {
    use std::sync::{Arc, atomic::{AtomicU32, Ordering}};

    let (mut polls, events) = (0u32, RefCell::new(Vec::new()));
    for frame in 1..=120u32 {
        events.borrow_mut().clear();
        create_frame_encoder_with(
            rune_gpu::Backend::Dx12, 0x8086, false,
            || events.borrow_mut().push("create"),
            || { events.borrow_mut().push("poll"); polls += 1; Ok(rune_gpu::PollStatus::QueueEmpty) },
            || events.borrow_mut().push("mark_lost"),
        );
        assert_eq!(*events.borrow(), vec!["poll", "create"], "Intel DX12 frame {frame} must poll before create");
    }
    assert_eq!(polls, 120, "Intel DX12 must poll every frame with no 60-frame deferral");

    let mut lost_polls = 0u32;
    events.borrow_mut().clear();
    create_frame_encoder_with(
        rune_gpu::Backend::Dx12, 0x8086, true,
        || events.borrow_mut().push("create"),
        || { events.borrow_mut().push("poll"); lost_polls += 1; Ok(rune_gpu::PollStatus::QueueEmpty) },
        || events.borrow_mut().push("mark_lost"),
    );
    assert_eq!(*events.borrow(), vec!["create"], "lost Intel DX12 must skip polling");
    assert_eq!(lost_polls, 0);

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    if encoder_poll_order(gpu.backend(), gpu.vendor(), false) == EncoderPoll::Skip { return; }
    let retired = Arc::new(AtomicU32::new(0));
    let mut retired_before_60 = false;
    for frame in 1..=65u32 {
        let enc = create_frame_encoder(&gpu);
        gpu.queue.submit([enc.finish()]);
        let count = Arc::clone(&retired);
        gpu.queue.on_submitted_work_done(move || { count.fetch_add(1, Ordering::Release); });
        if frame == 1 {
            for probes in 0..45u32 {
                if retired.load(Ordering::Acquire) > 0 { break; }
                std::thread::sleep(Duration::from_millis(if probes < 4 { 5 } else { 50 }));
                let _enc = create_frame_encoder(&gpu);
            }
        }
        retired_before_60 |= frame < 60 && retired.load(Ordering::Acquire) > 0;
    }
    let deadline = crate::time::now() + Duration::from_secs(5);
    while retired.load(Ordering::Acquire) < 65 && crate::time::now() < deadline {
        let _enc = create_frame_encoder(&gpu);
        if retired.load(Ordering::Acquire) < 65 { std::thread::sleep(Duration::from_millis(2)); }
    }
    assert!(retired_before_60, "submissions must retire before frame 60 on {:?}", gpu.backend());
    assert_eq!(retired.load(Ordering::Acquire), 65, "all 65 submissions must retire on {:?}", gpu.backend());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn create_frame_encoder_caches_backend_and_retires_finished_work() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let info = gpu.adapter.get_info();
    let limits = gpu.device.limits();
    assert_eq!(gpu.backend(), info.backend);
    assert_eq!(gpu.vendor(), info.vendor);
    assert_eq!(gpu.device_type(), info.device_type);
    assert_eq!(gpu.device_type(), info.device_type);
    assert_eq!(gpu.max_texture_dimension_2d(), limits.max_texture_dimension_2d);
    assert_eq!(gpu.max_texture_dimension_2d(), limits.max_texture_dimension_2d);

    let enc = create_frame_encoder(&gpu);
    gpu.queue.submit([enc.finish()]);

    if encoder_poll_order(gpu.backend(), info.vendor, false) != EncoderPoll::Skip {
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        gpu.queue.on_submitted_work_done(move || flag.store(true, Ordering::Release));
        let deadline = crate::time::now() + Duration::from_secs(2);
        while !done.load(Ordering::Acquire) && crate::time::now() < deadline {
            let _enc = create_frame_encoder(&gpu);
            if !done.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(
            done.load(Ordering::Acquire),
            "create_frame_encoder must retire finished {:?} work via PollType::Poll",
            gpu.backend()
        );
    }

    gpu.mark_lost();
    let _lost_enc = create_frame_encoder(&gpu);
    assert!(gpu.is_lost());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sync_effect_slices_skips_identical_re_sync_and_updates_on_change() {
    use crate::render::{
        BackdropFilterDraw, ElementShaderDraw, LayerMaskDraw, LayerMotionBlurDraw,
        LayerScrollFadeBlurDraw, OFFSCREEN_FORMAT, ScrollFadeBlurEdge, ScrollFadeExemptRange,
    };
    use rune_render_core::ShaderSpec;

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    let shader = ElementShaderDraw::new(
        1,
        ShaderSpec::new("@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4(1.0); }"),
        [64.0, 64.0],
        [0.0, 0.0, 64.0, 64.0],
        1.0,
        0.25,
        [[0.0; 4]; 16],
        0,
    );
    let mask = LayerMaskDraw::new(2, [0.0, 0.0, 64.0, 64.0], 0.0, &[(0.0, 0.0), (1.0, 1.0)]);
    let mb = LayerMotionBlurDraw::new(
        3,
        [0.0, 0.0, 64.0, 64.0],
        [32.0, 32.0],
        [8.0, 0.0],
        [0.0; 4],
        16.0,
        true,
    )
    .expect("active motion blur");
    let mut sfb = LayerScrollFadeBlurDraw::new(
        4,
        [0.0, 0.0, 128.0, 128.0],
        [
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge { strip_width_px: 20.0, sigma_edge_px: 3.0 },
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
        ],
    )
    .expect("active scroll fade blur");
    sfb.exempt_ranges.push(ScrollFadeExemptRange { start: 5, end: 8, edge_mask: 0b0010 });
    sfb.refresh_hash();
    let bf = BackdropFilterDraw::new(9, crate::ColorMatrix::brightness(1.2));

    renderer.core.sync_effect_slices(
        std::slice::from_ref(&shader),
        std::slice::from_ref(&mask),
        std::slice::from_ref(&mb),
        std::slice::from_ref(&sfb), &[],
        std::slice::from_ref(&bf),
    );
    let exempt_ptr_before = renderer.core.layers.pending_scroll_fade_blurs[0].exempt_ranges.as_ptr();

    // Identical second sync (as between `prepare_gpu_resources_with` and `draw_default_ui`) skips cloning.
    renderer.core.sync_effect_slices(
        std::slice::from_ref(&shader),
        std::slice::from_ref(&mask),
        std::slice::from_ref(&mb),
        std::slice::from_ref(&sfb), &[],
        std::slice::from_ref(&bf),
    );
    assert_eq!(
        renderer.core.layers.pending_scroll_fade_blurs[0].exempt_ranges.as_ptr(),
        exempt_ptr_before,
        "identical sync_effect_slices must not re-clone LayerScrollFadeBlurDraw::exempt_ranges",
    );

    // Mutating any slice propagates immediately.
    let mask2 = LayerMaskDraw::new(2, [0.0, 0.0, 64.0, 64.0], 1.0, &[(0.0, 0.0), (1.0, 1.0)]);
    renderer.core.sync_effect_slices(&[], &[mask2.clone()], &[], &[], &[], &[]);
    assert!(renderer.core.layers.pending_shaders.is_empty());
    assert_eq!(renderer.core.layers.pending_masks, vec![mask2]);
    assert!(renderer.core.layers.pending_motion_blurs.is_empty());
    assert!(renderer.core.layers.pending_scroll_fade_blurs.is_empty());
    assert!(renderer.core.layers.pending_backdrop_filters.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compositor_render_syncs_effect_slices_before_prepare_ui_and_draw_with() {
    use crate::compose::{Compositor, Frame};
    use crate::frame::compositor::{CompositorArgs, render as render_compositor};
    use crate::render::{ElementShaderDraw, LayerMaskDraw, LayerMotionBlurDraw, OFFSCREEN_FORMAT, Offscreen};
    use rune_render_core::ShaderSpec;

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 32, 32);
    let mut rt = Runtime::new((), |_, _| el().size(32.0, 32.0), (32.0, 32.0), Env::default());
    rt.frame(0.0);

    #[derive(Clone, Copy)]
    enum Mode { EmptyDrawWith, InspectOnly, ClearShaderThenPrepare }
    struct Probe { mode: Mode, seen: (usize, Option<f32>, usize, usize), caps: (usize, usize, usize) }
    impl Compositor<()> for Probe {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            let l = &f.ui.core.layers;
            self.seen = (l.pending_shaders.len(), l.pending_shaders.first().map(|s| s.params[0][0]), l.pending_masks.len(), l.pending_motion_blurs.len());
            self.caps = (l.pending_shaders.capacity(), l.pending_masks.capacity(), l.pending_motion_blurs.capacity());
            match self.mode {
                Mode::EmptyDrawWith => {
                    let clear = f.rt.clear_color();
                    f.prepare_ui();
                    f.ui.draw_with(f.encoder, f.target, clear, &mut |_, _| {});
                }
                Mode::InspectOnly => {}
                Mode::ClearShaderThenPrepare => {
                    f.ui.set_element_shaders(&[]);
                    f.prepare_ui();
                }
            }
        }
    }

    let run = |mode: Mode, rt: &mut Runtime<()>, ui: &mut Renderer| -> Probe {
        let mut probe = Probe { mode, seen: (0, None, 0, 0), caps: (0, 0, 0) };
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        assert!(!render_compositor(Some(&mut probe), rt, CompositorArgs {
            device: &gpu.device, queue: &gpu.queue, encoder: &mut encoder, target: &target.view,
            format: OFFSCREEN_FORMAT, size: (32, 32), dt: 0.0, update_ms: 0.0, ui,
        }));
        let _ = ui.submit(&gpu.queue, encoder);
        probe
    };

    // Empty slices stay empty without allocating and `prepare_ui` + `draw_with` succeeds.
    let p0 = run(Mode::EmptyDrawWith, &mut rt, &mut renderer);
    assert_eq!((p0.seen, p0.caps), ((0, None, 0, 0), (0, 0, 0)));

    // Populated slices sync before `Compositor::render` without `prepare_gpu_resources` or `draw_default_ui`.
    let mut params = [[0.0; 4]; 16];
    params[0][0] = 0.25;
    let spec = ShaderSpec::new("@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4(1.0); }");
    let shader = ElementShaderDraw::new(1, spec, [32.0, 32.0], [0.0, 0.0, 32.0, 32.0], 1.0, 0.0, params, 1);
    let mask = LayerMaskDraw::new(2, [0.0, 0.0, 32.0, 32.0], 0.0, &[(0.0, 0.0), (1.0, 1.0)]);
    let mb = LayerMotionBlurDraw::new(3, [0.0, 0.0, 32.0, 32.0], [16.0, 16.0], [4.0, 0.0], [0.0; 4], 8.0, true).expect("active motion blur");
    let paint = &mut rt.core_mut().paint;
    paint.element_shaders.push(shader.clone());
    paint.layer_masks.push(mask.clone());
    paint.layer_motion_blurs.push(mb.clone());
    assert_eq!(run(Mode::InspectOnly, &mut rt, &mut renderer).seen, (1, Some(0.25), 1, 1));

    // Uniform updates propagate on the next frame; `prepare_ui` preserves an explicit `f.ui` override.
    rt.core_mut().paint.element_shaders[0].params[0][0] = 0.75;
    assert_eq!(run(Mode::InspectOnly, &mut rt, &mut renderer).seen, (1, Some(0.75), 1, 1));
    rt.core_mut().paint.layer_masks.clear();
    rt.core_mut().paint.layer_motion_blurs.clear();
    assert_eq!(run(Mode::ClearShaderThenPrepare, &mut rt, &mut renderer).seen, (1, Some(0.75), 0, 0));
    assert!(renderer.core.layers.pending_shaders.is_empty());

    // `draw_ui()` itself clears stale non-empty pending slices when `rt` is empty.
    rt.core_mut().paint.element_shaders.clear();
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        renderer.set_element_shaders(&[shader]);
        renderer.set_layer_masks(&[mask]);
        renderer.set_layer_motion_blurs(&[mb]);
        let l = &renderer.core.layers;
        assert_eq!((l.pending_shaders.len(), l.pending_masks.len(), l.pending_motion_blurs.len()), (1, 1, 1));
        let mut f = Frame {
            device: &gpu.device, queue: &gpu.queue, encoder: &mut encoder, target: &target.view,
            format: OFFSCREEN_FORMAT, size: (32, 32), dt: 0.0, update_ms: 0.0,
            rt: &mut rt, ui: &mut renderer,
        };
        f.draw_ui();
    }
    let _ = renderer.submit(&gpu.queue, encoder);
    let l = &renderer.core.layers;
    assert!(l.pending_shaders.is_empty() && l.pending_masks.is_empty() && l.pending_motion_blurs.is_empty());
}
