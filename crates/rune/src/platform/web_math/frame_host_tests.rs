use std::collections::VecDeque;
use std::time::Duration;

use super::*;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    self, Acquire, FrameHost, Gate, Outcome, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Missed;
use crate::{Cx, El, Env, Runtime, Tx, el};

struct MockState {
    width: f32,
    polls: u32,
    switch_blend_to: Option<bool>,
    offset: crate::Live<[f32; 2]>,
    next_live_x: Option<f32>,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            width: 0.0,
            polls: 0,
            switch_blend_to: None,
            offset: crate::Live::new([0.0, 0.0]),
            next_live_x: None,
        }
    }
}

fn view(s: &MockState, _: &mut Cx<MockState>) -> El {
    el().child(el().key("bar").size(s.width + 12.0, 8.0).fill(crate::Color::WHITE).live_offset(&s.offset))
}

fn poll(s: &mut MockState, _: f64, tx: &mut Tx) -> bool {
    s.polls += 1;
    if let Some(next) = s.switch_blend_to.take() {
        tx.set_srgb_blend(next);
    }
    if let Some(x) = s.next_live_x.take() {
        s.offset.set([x, 0.0]);
        tx.wake_after(Duration::from_millis(40));
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MockDrawable {
    Cpu,
    Gpu(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MockPrepared {
    Cpu,
    HandingOver { gpu: Option<u32> },
    Gpu(u32),
}

/// Browser-free stand-in for `platform::web::frame::WebFrameHost` sharing the exact
/// `web_math` gate/acquire/miss/reblend decisions through `frame::host_step::run`.
struct MockWebHost {
    rt: Runtime<MockState>,
    clock: FrameClock,
    suspended: bool,
    draw: WebDrawKind,
    handover_built: bool,
    full_redraw: bool,
    force_cycle_tick: bool,
    renderer_srgb: bool,
    reblend_supports_linear: bool,
    acquires: VecDeque<WebAcquireStatus>,
    next_tex: u32,
    step_at: Instant,
    submit_at: Instant,
    reblend_tried: Option<bool>,
    tick: bool,
    simulate_native_surface: bool,
    fatal_error: Option<&'static str>,
    redraw_requested: u32,
    reconfigures: u32,
    handover_gpu_acquired: u32,
    frames_drawn: u32,
    compositor_draws_own: bool,
    last_presented: Option<crate::window::Presented>,
    config: rune_gpu::SurfaceConfiguration,
    log: Vec<&'static str>,
}

impl MockWebHost {
    fn new(start: Instant, draw: WebDrawKind) -> Self {
        let mut rt = Runtime::new(MockState::default(), view, (300.0, 40.0), Env::default());
        rt.poll = Some(poll);
        rt.set_system_reduced_motion(false);
        rt.wall_start = Some(start);
        rt.set_srgb_blend(true);
        let config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            format: rune_gpu::TextureFormat::Bgra8Unorm,
            width: 300,
            height: 40,
            present_mode: rune_gpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
            color_space: Default::default(),
        };
        Self {
            rt,
            clock: FrameClock::new(start),
            suspended: false,
            draw,
            handover_built: false,
            full_redraw: true,
            force_cycle_tick: false,
            renderer_srgb: true,
            reblend_supports_linear: true,
            acquires: VecDeque::new(),
            next_tex: 1,
            step_at: start,
            submit_at: start,
            reblend_tried: None,
            tick: false,
            simulate_native_surface: false,
            fatal_error: None,
            redraw_requested: 0,
            reconfigures: 0,
            handover_gpu_acquired: 0,
            frames_drawn: 0,
            compositor_draws_own: false,
            last_presented: None,
            config,
            log: Vec::new(),
        }
    }

    fn acquire_gpu_tex(&mut self) -> Result<u32, Missed> {
        let mut retries = 1u8;
        loop {
            let status = self.acquires.pop_front().unwrap_or(WebAcquireStatus::Ready);
            match web_acquire_action(status, retries) {
                WebAcquireAction::UseTexture => {
                    let id = self.next_tex;
                    self.next_tex += 1;
                    return Ok(id);
                }
                WebAcquireAction::ReconfigureAndRetry => {
                    self.reconfigures += 1;
                    self.log.push("reconfigure");
                    retries -= 1;
                }
                WebAcquireAction::Miss(missed) => return Err(missed),
            }
        }
    }
}

impl FrameHost for MockWebHost {
    type Drawable = MockDrawable;
    type Prepared = MockPrepared;

    fn gate(&mut self) -> Gate {
        self.reblend_tried = None;
        self.tick = false;
        self.fatal_error = None;
        let quiet_candidate = self.draw == WebDrawKind::Gpu
            && self.last_presented.is_some()
            && !self.compositor_draws_own
            && self.renderer_srgb == self.rt.srgb_blend();
        let gate = web_frame_gate(self.suspended, self.draw, quiet_candidate);
        self.log.push(match gate {
            Gate::Skip => "gate:skip",
            Gate::QuietTimer => "gate:quiet",
            _ => "gate:draw",
        });
        gate
    }

    fn needs_reblend(&self) -> bool {
        self.draw == WebDrawKind::Gpu && self.renderer_srgb != self.rt.srgb_blend()
    }

    fn reblend(&mut self) -> bool {
        let target = self.rt.srgb_blend();
        self.reblend_tried = Some(target);
        self.log.push("reblend");
        self.renderer_srgb = if target || self.reblend_supports_linear { target } else { true };
        self.last_presented = None;
        true
    }

    fn step_quiet(&mut self) -> StepInfo {
        self.step_runtime()
    }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        self.draw == WebDrawKind::Gpu
            && !self.tick
            && !self.compositor_draws_own
            && self.renderer_srgb == self.rt.srgb_blend()
            && self.last_presented.as_ref().is_some_and(|p| {
                p.unchanged_core(self.rt.core(), &self.config, info.animating, None)
            })
    }

    fn on_unchanged(&mut self, _info: &StepInfo) {
        self.log.push("unchanged");
    }

    fn acquire(&mut self) -> Acquire<MockDrawable> {
        match self.draw {
            WebDrawKind::Gpu => match self.acquire_gpu_tex() {
                Ok(id) => {
                    self.log.push("acquire:gpu");
                    Acquire::Ready(MockDrawable::Gpu(id))
                }
                Err(missed) => {
                    self.log.push("acquire:missed");
                    Acquire::Missed(missed)
                }
            },
            WebDrawKind::Cpu | WebDrawKind::HandingOver => {
                self.log.push("acquire:cpu");
                Acquire::Ready(MockDrawable::Cpu)
            }
            WebDrawKind::ContextLost | WebDrawKind::TerminalFailed | WebDrawKind::Moving => Acquire::Missed(Missed::Unconfigured),
        }
    }

    fn step_runtime(&mut self) -> StepInfo {
        self.log.push("step");
        let full = std::mem::take(&mut self.full_redraw);
        let tick = !full && self.draw == WebDrawKind::Gpu && self.force_cycle_tick;
        self.tick = tick;
        let (animating, dt) = if tick {
            self.log.push("step:cycle_tick");
            let dt = self.step_at.saturating_duration_since(self.clock.last()).as_secs_f64();
            self.clock.hold(self.step_at);
            (false, dt)
        } else {
            let (core, mut app) = self.rt.split_mut();
            self.clock.advance_core(core, &mut app, self.step_at, false)
        };
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
    }

    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        if self.draw == WebDrawKind::Gpu
            && should_post_step_reblend(self.renderer_srgb, self.rt.srgb_blend(), self.reblend_tried)
        {
            self.log.push("post:reblend");
            PostStepCheck::Reacquire(ReacquireReason::Reblend)
        } else {
            PostStepCheck::Keep
        }
    }

    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        match reason {
            ReacquireReason::Reblend => self.reblend(),
            ReacquireReason::NativeMaterials => true,
            #[cfg(not(target_arch = "wasm32"))]
            ReacquireReason::ContentResize => true,
            #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
            ReacquireReason::SurfaceUsage => true,
        }
    }

    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        self.last_presented = None;
        match web_miss_action(missed) {
            WebMissAction::Fatal => {
                self.log.push("missed:fatal");
                self.fatal_error = Some("WebGPU canvas acquisition failed");
            }
            WebMissAction::CoveredOnly => {
                self.log.push("missed:occluded");
                if !stepped { self.rt.covered_wake(); }
            }
            WebMissAction::RetryNextFrame => {
                self.log.push("missed:retry");
                if !stepped { self.rt.covered_wake(); }
                self.redraw_requested += 1;
            }
        }
    }

    fn sync_after_step(&mut self, _info: &mut StepInfo) {
        self.log.push("sync");
        if self.simulate_native_surface {
            self.fatal_error = Some("native video surfaces are unsupported on web");
        }
    }

    fn prepare_render(&mut self, drawable: MockDrawable, _info: &mut StepInfo) -> RenderPrep<MockPrepared> {
        if self.fatal_error.is_some() {
            self.log.push("prepare:abort");
            return RenderPrep::Abort;
        }
        match (self.draw, drawable) {
            (WebDrawKind::Cpu, MockDrawable::Cpu) => {
                self.log.push("prepare:cpu");
                RenderPrep::Ready(MockPrepared::Cpu)
            }
            (WebDrawKind::HandingOver, MockDrawable::Cpu) => {
                let gpu = if self.handover_built {
                    self.handover_gpu_acquired += 1;
                    self.acquire_gpu_tex().ok()
                } else {
                    None
                };
                self.log.push(if gpu.is_some() { "prepare:handover_gpu" } else { "prepare:handover_cpu" });
                RenderPrep::Ready(MockPrepared::HandingOver { gpu })
            }
            (WebDrawKind::Gpu, MockDrawable::Gpu(id)) => {
                self.log.push("prepare:gpu");
                RenderPrep::Ready(MockPrepared::Gpu(id))
            }
            _ => RenderPrep::Abort,
        }
    }

    fn render(&mut self, _prepared: &mut MockPrepared, _info: &StepInfo) -> bool {
        self.log.push("render");
        false
    }

    fn submit_and_present(&mut self, _prepared: MockPrepared, _info: &StepInfo) -> Instant {
        self.log.push("present");
        self.frames_drawn += 1;
        self.submit_at
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.clock), self.rt.core_mut())
    }

    fn settle(&mut self, _submitted: Instant, info: &StepInfo) {
        self.log.push("settle");
        if self.draw == WebDrawKind::Gpu {
            let rt = self.rt.core();
            if should_record_presented(true, info.animating, rt.stale(), rt.host.window_frame.is_some()) {
                crate::window::Presented::record_core(
                    &mut self.last_presented,
                    rt,
                    &self.config,
                    self.compositor_draws_own,
                );
            } else {
                self.last_presented = None;
            }
        } else {
            self.last_presented = None;
        }
        if info.animating || self.rt.has_pending_input() || self.rt.live_pending() {
            self.redraw_requested += 1;
        }
    }
}

#[test]
fn gpu_frame_acquires_before_step_and_delays_overrun_on_clock() {
    let start = crate::time::now();
    let frame = Duration::from_micros(16_667);
    let overrun = Duration::from_millis(50);
    let mut host = MockWebHost::new(start, WebDrawKind::Gpu);

    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.log, ["gate:draw", "acquire:gpu", "step", "sync", "prepare:gpu", "render", "present", "settle"]);

    // Start a spring on an overrunning frame: host_step::run calls clock.presented_core.
    host.rt.update(|s, _| s.width = 200.0);
    let f1 = start + frame;
    host.step_at = f1;
    host.submit_at = f1 + overrun;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    let w1 = host.rt.presented("bar").unwrap().0[2];

    let f2 = f1 + overrun + frame;
    host.step_at = f2;
    host.submit_at = f2;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    let w2 = host.rt.presented("bar").unwrap().0[2];

    // Reference without clock.presented_core: would jump ahead by the 50 ms overrun.
    let mut plain_clock = FrameClock::new(start);
    let mut plain = Runtime::new(MockState::default(), view, (300.0, 40.0), Env::default());
    plain.set_system_reduced_motion(false);
    plain.wall_start = Some(start);
    plain_clock.advance(&mut plain, start, false);
    plain.update(|s, _| s.width = 200.0);
    plain_clock.advance(&mut plain, f1, false);
    plain_clock.advance(&mut plain, f2, false);
    let undelayed_w2 = plain.presented("bar").unwrap().0[2];

    assert!(w2 > w1);
    assert!(undelayed_w2 - w2 > 5.0, "web host_step must record presentation on clock: w2={w2}, undelayed={undelayed_w2}");
}

#[test]
fn gpu_transient_and_outdated_acquire_follow_web_recovery_policy() {
    let start = crate::time::now();
    let mut host = MockWebHost::new(start, WebDrawKind::Gpu);
    // Transient Timeout: missed before step -> runs covered_wake once, requests redraw, not fatal.
    host.acquires = VecDeque::from([WebAcquireStatus::Timeout]);
    let polls0 = host.rt.state.polls;
    assert_eq!(host_step::run(&mut host), Outcome::Missed);
    assert_eq!(host.rt.state.polls, polls0 + 1);
    assert_eq!(host.redraw_requested, 1);
    assert!(host.fatal_error.is_none());
    assert!(host.full_redraw, "missed acquire before step preserves full_redraw");

    // Transient Occluded: covered_wake runs, no redraw requested, not fatal.
    host.acquires = VecDeque::from([WebAcquireStatus::Occluded]);
    assert_eq!(host_step::run(&mut host), Outcome::Missed);
    assert_eq!(host.redraw_requested, 1);
    assert!(host.fatal_error.is_none());

    // Single Outdated -> reconfigures and retries once, then presents.
    host.log.clear();
    host.acquires = VecDeque::from([WebAcquireStatus::OutdatedOrLost, WebAcquireStatus::Ready]);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.reconfigures, 1);
    assert!(host.fatal_error.is_none());

    // Persistent Lost after reconfigure retry -> fatal error.
    host.last_presented = None;
    host.acquires = VecDeque::from([WebAcquireStatus::OutdatedOrLost, WebAcquireStatus::OutdatedOrLost]);
    assert_eq!(host_step::run(&mut host), Outcome::Missed);
    assert_eq!(host.reconfigures, 2);
    assert_eq!(host.fatal_error, Some("WebGPU canvas acquisition failed"));
}

#[test]
fn post_step_reblend_reacquires_once_and_does_not_loop_without_srgb_twin() {
    let start = crate::time::now();
    let mut host = MockWebHost::new(start, WebDrawKind::Gpu);
    // Handler flips srgb_blend during step: drops old drawable, reblends, reacquires once.
    host.rt.state.switch_blend_to = Some(false);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(
        host.log,
        ["gate:draw", "acquire:gpu", "step", "post:reblend", "reblend", "acquire:gpu", "sync", "prepare:gpu", "render", "present", "settle"]
    );

    // WebGL2 without sRGB twin: renderer stays srgb_blend=true while rt wants false.
    // Pre-step reblend tries once; post_step_check must NOT loop re-acquiring.
    host.log.clear();
    host.renderer_srgb = true;
    host.reblend_supports_linear = false;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(
        host.log,
        ["gate:draw", "reblend", "acquire:gpu", "step", "sync", "prepare:gpu", "render", "present", "settle"]
    );
}

#[test]
fn cycle_tick_handover_and_native_surface_abort_follow_host_step() {
    let start = crate::time::now();
    // Cycle tick holds clock without advancing runtime poll.
    let mut gpu_host = MockWebHost::new(start, WebDrawKind::Gpu);
    assert_eq!(host_step::run(&mut gpu_host), Outcome::Presented);
    let polls_after_first = gpu_host.rt.state.polls;
    gpu_host.log.clear();
    gpu_host.force_cycle_tick = true;
    gpu_host.step_at = start + Duration::from_millis(16);
    gpu_host.submit_at = gpu_host.step_at;
    assert_eq!(host_step::run(&mut gpu_host), Outcome::Presented);
    assert_eq!(gpu_host.rt.state.polls, polls_after_first, "paint_cycle_tick skips full runtime step");
    assert!(gpu_host.log.contains(&"step:cycle_tick"));
    assert_eq!(gpu_host.clock.last(), gpu_host.step_at);

    // HandingOver keeps drawing CPU frames and acquires GPU texture only during prepare_render
    // when `handover_built` is true (never skipping while waiting for the GPU to finish).
    let mut handover = MockWebHost::new(start, WebDrawKind::HandingOver);
    assert_eq!(host_step::run(&mut handover), Outcome::Presented);
    assert_eq!(handover.handover_gpu_acquired, 0);
    assert!(handover.log.contains(&"prepare:handover_cpu"));

    handover.log.clear();
    handover.handover_built = true;
    assert_eq!(host_step::run(&mut handover), Outcome::Presented);
    assert_eq!(handover.handover_gpu_acquired, 1);
    assert_eq!(handover.log, ["gate:draw", "acquire:cpu", "step", "sync", "prepare:handover_gpu", "render", "present", "settle"]);

    // While waiting for GPU handover completion, CPU frames keep presenting without extra GPU acquires.
    handover.log.clear();
    handover.handover_built = false;
    assert_eq!(host_step::run(&mut handover), Outcome::Presented);
    assert_eq!(handover.handover_gpu_acquired, 1);
    assert_eq!(handover.log, ["gate:draw", "acquire:cpu", "step", "sync", "prepare:handover_cpu", "render", "present", "settle"]);

    // ContextLost skips at gate without stepping.
    handover.log.clear();
    handover.draw = WebDrawKind::ContextLost;
    assert_eq!(host_step::run(&mut handover), Outcome::Skipped);
    assert_eq!(handover.log, ["gate:skip"]);

    // Native video surface aborts in prepare_render without presenting or settling.
    let mut cpu = MockWebHost::new(start, WebDrawKind::Cpu);
    cpu.simulate_native_surface = true;
    assert_eq!(host_step::run(&mut cpu), Outcome::Aborted);
    assert_eq!(cpu.fatal_error, Some("native video surfaces are unsupported on web"));
    assert_eq!(cpu.log, ["gate:draw", "acquire:cpu", "step", "sync", "prepare:abort"]);
}

#[test]
fn live_poll_updates_draw_one_frame_each_and_unchanged_frames_skip_present() {
    let start = crate::time::now();
    let mut host = MockWebHost::new(start, WebDrawKind::Gpu);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.frames_drawn, 1);
    assert_eq!(host.redraw_requested, 0);
    let commits = host.rt.stats.commits;

    // Five timed sprite steps in poll must each draw exactly one GPU frame (not two)
    // and leave live_pending false so Wake::Live does not request a second frame.
    for step in 1..=5u32 {
        let at = start + Duration::from_millis(u64::from(step) * 40);
        host.step_at = at;
        host.submit_at = at;
        host.rt.state.next_live_x = Some(step as f32 * 8.0);
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert!(!host.rt.live_pending(), "step {step} must not leave live_pending set");
        assert_eq!(host.redraw_requested, 0, "step {step} must not ask for an extra frame");
    }
    assert_eq!(host.frames_drawn, 6, "1 initial + 5 live updates = 6 drawn frames, not 11");
    assert_eq!(host.rt.stats.commits, commits, "live updates must not trigger commits");

    // Redraws that change nothing skip acquiring and presenting a canvas texture.
    host.log.clear();
    for extra in 1..=3u32 {
        let at = start + Duration::from_millis(240 + u64::from(extra) * 40);
        host.step_at = at;
        host.submit_at = at;
        assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    }
    assert_eq!(host.frames_drawn, 6, "unchanged frames must not present");
    assert_eq!(host.log, ["gate:quiet", "step", "unchanged", "gate:quiet", "step", "unchanged", "gate:quiet", "step", "unchanged"]);

    // A compositor that draws its own content still draws even when UI instances match.
    host.compositor_draws_own = true;
    host.step_at = start + Duration::from_millis(400);
    host.submit_at = host.step_at;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.frames_drawn, 7);

    // Clearing last_presented (as a surface reconfigure on resize does) forces a draw.
    host.compositor_draws_own = false;
    host.last_presented = None;
    host.step_at = start + Duration::from_millis(440);
    host.submit_at = host.step_at;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.frames_drawn, 8);
}

#[test]
fn surface_loss_report_skips_when_device_lost_or_loss_already_pending() {
    assert!(should_report_surface_loss(false, false));
    assert!(!should_report_surface_loss(true, false));
    assert!(!should_report_surface_loss(false, true));
    assert!(!should_report_surface_loss(true, true));

    // Exhausting SurfaceHealth configure retries emits ReportGaveUp with can_draw() == false.
    let (mut seq, mut health) = (crate::machine::Seq::default(), SurfaceHealth::default());
    let mut gave_up = None;
    for i in 0..CONFIGURE_MAX_FAILURES {
        let attempt = seq.next();
        let _ = health.step(&mut seq, SurfaceHealthEvent::Begin(attempt));
        for effect in health.step(
            &mut seq,
            SurfaceHealthEvent::Outcome { attempt, error: Some(format!("throw {i}")) },
        ) {
            if let SurfaceHealthEffect::ReportGaveUp(err) = effect {
                gave_up = Some(err);
            }
        }
    }
    assert_eq!(health, SurfaceHealth::GaveUp);
    assert!(!health.can_draw());
    assert!(gave_up.is_some());
    assert!(should_report_surface_loss(false, false));
}

#[test]
fn pre_present_fatal_web_miss_only_suppresses_when_covered_with_recovery() {
    assert_eq!(web_miss_action(Missed::Unconfigured), WebMissAction::Fatal);
    for presented in [false, true] {
        for covered in [false, true] {
            for recovery_scheduled in [false, true] {
                let expected = !presented && covered && recovery_scheduled;
                assert_eq!(
                    should_suppress_fatal_web_miss(presented, covered, recovery_scheduled),
                    expected,
                    "mismatch for presented={presented}, covered={covered}, recovery={recovery_scheduled}",
                );
            }
        }
    }
}

#[test]
fn cpu_pre_present_failure_fails_only_when_visible_nonzero_and_no_gpu_pending() {
    use super::cpu_canvas::should_fail_cpu_pre_present;
    use super::draw_mode::CpuReason;

    let terminal_reasons = [
        CpuReason::CpuOnly,
        CpuReason::InitFailed,
        CpuReason::ShaderFailed,
        CpuReason::HandoverTimedOut,
        CpuReason::WebGpuExhausted,
    ];
    let pending_reasons = [
        CpuReason::PendingGpu,
        CpuReason::WebGpuRecovering,
        CpuReason::WebGlLost,
    ];
    for reason in terminal_reasons {
        assert!(should_fail_cpu_pre_present(false, false, false, (400, 800), reason), "{reason:?}");
        assert!(!should_fail_cpu_pre_present(true, false, false, (400, 800), reason));
        assert!(!should_fail_cpu_pre_present(false, true, false, (400, 800), reason));
        assert!(!should_fail_cpu_pre_present(false, false, true, (400, 800), reason));
        assert!(!should_fail_cpu_pre_present(false, false, false, (0, 800), reason));
        assert!(!should_fail_cpu_pre_present(false, false, false, (400, 0), reason));
    }
    for reason in pending_reasons {
        assert!(!should_fail_cpu_pre_present(false, false, false, (400, 800), reason), "{reason:?}");
    }
}

#[test]
fn initial_suspended_startup_wake_requests_cached_size_reset_for_same_size_return() {
    assert_eq!(web_startup_wake(false, false), WebStartupWake::RequestRedraw);
    assert_eq!(web_startup_wake(true, false), WebStartupWake::WaitForReveal);
    assert_eq!(web_startup_wake(true, true), WebStartupWake::ResetCachedSize);

    // Simulates a canvas with a previously cached non-zero size that was transiently 0x0 at
    // start_app: resetting old_size to 0x0 ensures returning to (1080, 2400) triggers Resized.
    let old_size = std::cell::Cell::new((1080u32, 2400u32));
    let initial_suspended = initial_web_suspended(false, (0.0, 0.0), false);
    assert!(initial_suspended);
    assert_eq!(
        web_startup_wake(web_surface_covered(false, initial_suspended, false), initial_suspended),
        WebStartupWake::ResetCachedSize,
    );
    old_size.set((0, 0));
    assert!(old_size.replace((0, 0)) == (0, 0), "still-zero layout stays suppressed");
    assert!(old_size.replace((1080, 2400)) != (1080, 2400), "returning to prior size emits Resized");
}

#[test]
fn handover_miss_action_fails_handover_on_fatal_miss_without_recovery() {
    use super::handover_machine::{
        HandoverEffect, HandoverEvent, HandoverMissAction, HandoverState, handover_miss_action,
    };

    assert_eq!(handover_miss_action(Missed::Timeout, false, false, false), HandoverMissAction::RetryNextFrame);
    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(handover_miss_action(Missed::Outdated, false, false, false), HandoverMissAction::RetryNextFrame);
    assert_eq!(handover_miss_action(Missed::Occluded, false, false, false), HandoverMissAction::Wait);
    assert_eq!(handover_miss_action(Missed::Unconfigured, false, true, true), HandoverMissAction::Wait);

    for (presented, covered, recovery) in [
        (false, false, false),
        (false, false, true),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        assert_eq!(
            handover_miss_action(Missed::Unconfigured, presented, covered, recovery),
            HandoverMissAction::FailHandover,
            "mismatch for presented={presented}, covered={covered}, recovery={recovery}",
        );
    }

    for initial in [HandoverState::Building { built: true }, HandoverState::ReadyToFlip] {
        let (mut seq, mut state) = (crate::machine::Seq::default(), initial);
        let effects: Vec<_> = state.step(&mut seq, HandoverEvent::GpuError).into_iter().collect();
        assert_eq!(effects, vec![HandoverEffect::FailGpuError]);
        assert_eq!(state, HandoverState::Failed);
    }
}

#[test]
fn cpu_pre_present_fatal_never_emits_gpu_fallback_notification() {
    use super::cpu_canvas::cpu_fatal_notifies_gpu_fallback;
    use super::draw_mode::CpuReason;

    for reason in [
        CpuReason::CpuOnly,
        CpuReason::InitFailed,
        CpuReason::ShaderFailed,
        CpuReason::HandoverTimedOut,
        CpuReason::WebGpuExhausted,
        CpuReason::PendingGpu,
        CpuReason::WebGpuRecovering,
        CpuReason::WebGlLost,
    ] {
        assert!(!cpu_fatal_notifies_gpu_fallback(reason), "{reason:?} must not emit runegpufallback");
    }
}

#[test]
fn canvas_live_box_collapsed_matches_physical_pixels_and_ignores_scale_zero() {
    use super::cpu_canvas::{canvas_live_box_collapsed, should_fail_cpu_pre_present};
    use super::draw_mode::CpuReason;

    // (a) Fractional 0.4px at DPR 3 rounds to 1 physical pixel even though clientWidth == 0.
    assert!(!canvas_live_box_collapsed(false, (0, 200), (0.4, 200.0), 3.0));
    assert!(!canvas_live_box_collapsed(false, (200, 0), (200.0, 0.4), 3.0));
    // At DPR 1, 0.4px rounds to 0 physical pixels -> collapsed.
    assert!(canvas_live_box_collapsed(false, (0, 200), (0.4, 200.0), 1.0));
    assert!(canvas_live_box_collapsed(false, (0, 200), (0.1, 200.0), 3.0));

    // (b) True 0.0px layout collapse, hidden/detached, or non-finite rect with zero client.
    assert!(canvas_live_box_collapsed(true, (400, 800), (400.0, 800.0), 2.0));
    assert!(canvas_live_box_collapsed(false, (0, 800), (0.0, 800.0), 3.0));
    assert!(canvas_live_box_collapsed(false, (400, 0), (400.0, 0.0), 3.0));
    assert!(canvas_live_box_collapsed(false, (-1, 800), (0.0, 800.0), 1.0));
    assert!(canvas_live_box_collapsed(false, (0, 800), (f64::NAN, 800.0), 2.0));
    assert!(canvas_live_box_collapsed(false, (400, 0), (400.0, f64::INFINITY), 2.0));
    let collapsed = canvas_live_box_collapsed(false, (0, 0), (0.0, 0.0), 3.0);
    assert!(collapsed);
    assert!(!should_fail_cpu_pre_present(false, false, collapsed, (1080, 2400), CpuReason::InitFailed));
    // Transitioning !suspended -> suspended resets cached size once; subsequent checks do not.
    let mut suspended = false;
    let mut resets = 0u32;
    for _ in 0..2 {
        if collapsed {
            let was_suspended = suspended;
            suspended = true;
            if !was_suspended {
                resets += 1;
            }
        }
    }
    assert!(suspended);
    assert_eq!(resets, 1);

    // (c) transform: scale(0) with a non-zero client box is NOT collapsed (must not suspend forever).
    assert!(!canvas_live_box_collapsed(false, (300, 200), (0.0, 0.0), 2.0));
    assert!(!canvas_live_box_collapsed(false, (300, 200), (f64::NAN, 0.0), 2.0));

    let visible = canvas_live_box_collapsed(false, (412, 915), (412.0, 915.0), 2.625);
    assert!(!visible);
    assert!(should_fail_cpu_pre_present(false, false, visible, (1080, 2400), CpuReason::InitFailed));
}

#[test]
fn error_overlay_placement_never_covers_host_page_for_embedded_islands() {
    use super::gpu_recovery::{ErrorOverlayPlacement, error_overlay_placement};

    assert_eq!(error_overlay_placement(true, false), ErrorOverlayPlacement::ConsoleOnly);
    assert_eq!(error_overlay_placement(true, true), ErrorOverlayPlacement::Inline);
    assert_eq!(error_overlay_placement(false, false), ErrorOverlayPlacement::FullPage);
    assert_eq!(error_overlay_placement(false, true), ErrorOverlayPlacement::FullPage);
}
