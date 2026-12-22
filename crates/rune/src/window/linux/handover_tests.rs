use std::sync::atomic::Ordering;

use super::{
    AttachedGpuCheck, BUILD_SLOW, GpuJob, Pick, PickEffect, PickEvent, PickState, SurfaceMode,
    WatchAction, check_attached_gpu, defers_software, no_adapter_is_permanent,
    should_defer_adapter, should_defer_handover, step_pick,
};
use crate::gpu::fallback::Policy;
use crate::window::CpuFirst;
use crate::platform::cpu_frames::Put;
use crate::window::linux::cpu_frame::Cpu;

/// What reaches a window while its GPU is made and around the hand-over, as the host answers
/// each: with a frame, drawn by whichever side has the window (`Host::draw`).
#[derive(Clone, Copy, Debug)]
enum Event {
    /// A redraw: the compositor's frame callback, a timer's frame, an input event's.
    Redraw,
    /// The window is another size: the next frame is that size.
    Resize(u32, u32),
    /// The display's scale changed: the same window in more device pixels, painted whole.
    Scale(u32),
    /// The display lost the window's pixels and asks for them again (X11).
    Expose,
    /// A frame in which nothing changed.
    Still,
}

const EVENTS: [Event; 5] = [Event::Redraw, Event::Resize(320, 200), Event::Scale(2), Event::Expose, Event::Still];

/// The CPU's answer to `event`, through the one way the host has to a window's CPU frames
/// (`SurfaceMode::cpu`). True when the CPU drew.
fn cpu_frame(mode: &mut SurfaceMode, event: Event) -> bool {
    let Some(cpu) = mode.cpu() else { return false };
    let size = match event {
        Event::Resize(width, height) => (width, height),
        Event::Scale(scale) => (160 * scale, 100 * scale),
        Event::Redraw | Event::Expose | Event::Still => (160, 100),
    };
    if matches!(event, Event::Scale(_) | Event::Expose) { cpu.frames.forget(); }
    if cpu.frames.begin(size).is_none() { return false; }
    cpu.frames.present(if matches!(event, Event::Still) { Put::Rects(&[]) } else { Put::All });
    true
}

/// Every order of `EVENTS`.
fn orders() -> Vec<Vec<Event>> {
    fn go(rest: &[Event], order: &mut Vec<Event>, out: &mut Vec<Vec<Event>>) {
        if rest.is_empty() { return out.push(order.clone()); }
        for i in 0..rest.len() {
            let mut left = rest.to_vec();
            order.push(left.remove(i));
            go(&left, order, out);
            order.pop();
        }
    }
    let mut out = Vec::new();
    go(&EVENTS, &mut Vec::new(), &mut out);
    out
}

fn building(explicit_sync: bool) -> (SurfaceMode, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    building_at(explicit_sync, crate::time::now())
}

fn building_at(explicit_sync: bool, since: crate::time::Instant) -> (SurfaceMode, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let (cpu, sent) = Cpu::fake(explicit_sync);
    (
        SurfaceMode::Cpu {
            cpu,
            job: GpuJob::Building { tries: 1, latest: Default::default(), pick: Default::default(), since, slow_logged: false },
        },
        sent,
    )
}

#[test]
fn the_cpu_draws_every_event_until_the_switch_and_none_after_it() {
    for order in orders() {
        // The switch after each number of events, the rest of them after it.
        for at in 0..=order.len() {
            let (mut mode, sent) = building(true);
            let before = order[..at].iter().filter(|event| !matches!(event, Event::Still)).count();
            for &event in &order[..at] { assert!(cpu_frame(&mut mode, event), "{event:?} before the switch draws on the CPU"); }
            assert_eq!(sent.load(Ordering::Relaxed), before);
            assert_eq!(mode.switch(), Some(1));
            assert!(!mode.cpu_draws());
            for &event in &order[at..] { assert!(!cpu_frame(&mut mode, event), "{event:?} after the switch drew on the CPU"); }
            // The GPU's first frame presented (`handed`): the CPU's side goes.
            mode = SurfaceMode::Gpu;
            for &event in &order { assert!(!cpu_frame(&mut mode, event)); }
            assert_eq!(sent.load(Ordering::Relaxed), before, "a CPU frame reached the display after the switch ({order:?}, switch after {at})");
        }
    }
}

#[test]
fn a_window_switches_once_and_only_while_its_gpu_is_being_made() {
    for job in [GpuJob::Waiting { tries: 0, retry_at: None }, GpuJob::SoftwareDeferred, GpuJob::Failed] {
        let (cpu, sent) = Cpu::fake(false);
        let mut mode = SurfaceMode::Cpu { cpu, job };
        assert_eq!(mode.switch(), None);
        assert!(cpu_frame(&mut mode, Event::Redraw));
        assert_eq!(sent.load(Ordering::Relaxed), 1);
    }
    let (mut mode, _) = building(false);
    assert_eq!(mode.switch(), Some(1));
    assert_eq!(mode.switch(), None);
    assert_eq!(SurfaceMode::Gpu.switch(), None);
}

#[test]
fn a_failed_surface_gives_the_window_back_to_the_cpu_where_no_explicit_sync_is() {
    let (mut mode, sent) = building(false);
    assert!(cpu_frame(&mut mode, Event::Redraw));
    mode.switch();
    assert!(mode.switch_back(GpuJob::Waiting { tries: 1, retry_at: None }));
    assert!(mode.cpu_draws());
    // What the buffers hold counts as no frame's: the next one is painted whole.
    assert!(!mode.cpu().unwrap().frames.begin((160, 100)).unwrap().kept);
    assert!(cpu_frame(&mut mode, Event::Redraw));
    assert_eq!(sent.load(Ordering::Relaxed), 2);
}

#[test]
fn a_failed_surface_leaves_the_window_with_the_gpu_under_explicit_sync() {
    for order in orders().into_iter().take(12) {
        let (mut mode, sent) = building(true);
        assert!(cpu_frame(&mut mode, Event::Redraw));
        mode.switch();
        assert!(!mode.switch_back(GpuJob::Waiting { tries: 1, retry_at: None }));
        assert!(matches!(mode, SurfaceMode::Handing { tries: 1, .. }));
        for &event in &order { assert!(!cpu_frame(&mut mode, event)); }
        // A second failed try changes nothing.
        assert!(!mode.switch_back(GpuJob::Failed));
        for &event in &order { assert!(!cpu_frame(&mut mode, event)); }
        assert_eq!(sent.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn only_a_window_that_switched_goes_back() {
    let (mut mode, _) = building(false);
    assert!(!mode.switch_back(GpuJob::Failed));
    assert!(matches!(mode, SurfaceMode::Cpu { job: GpuJob::Building { tries: 1, .. }, .. }));
    assert!(!SurfaceMode::Gpu.switch_back(GpuJob::Failed));
}

#[test]
fn only_automatic_auto_or_gpu_hand_over_leaves_a_software_gpu_alone() {
    assert!(defers_software(CpuFirst::Auto, Policy::Automatic));
    assert!(!defers_software(CpuFirst::Auto, Policy::Pinned));
    assert!(defers_software(CpuFirst::Gpu, Policy::Automatic));
    assert!(!defers_software(CpuFirst::Gpu, Policy::Pinned));
    assert!(!defers_software(CpuFirst::Only, Policy::Automatic));
    assert!(!defers_software(CpuFirst::Off, Policy::Automatic));
}

#[test]
fn transparent_fallback_starts_with_failed_gpu_job_and_never_switches_or_retries() {
    let (cpu, sent) = Cpu::fake(false);
    let mut mode = SurfaceMode::Cpu { cpu, job: GpuJob::Failed };
    assert!(mode.cpu_draws());
    assert_eq!(mode.switch(), None, "GpuJob::Failed must never switch to GPU");
    assert!(cpu_frame(&mut mode, Event::Redraw));
    assert!(cpu_frame(&mut mode, Event::Resize(320, 200)));
    assert_eq!(sent.load(Ordering::Relaxed), 2);
    // GpuJob::Failed is not GpuJob::Waiting, so neither gpu_owed nor handover_deadline triggers.
    assert!(matches!(mode, SurfaceMode::Cpu { job: GpuJob::Failed, .. }));
}

#[test]
fn a_frame_that_needs_the_gpu_takes_the_software_one_a_thread_found() {
    // Pure state machine checks:
    // 1. Idle software adapter with no NeedsGpu -> SkipWarmFrame then DeferSoftware.
    let mut s = PickState::Pending { defer_software: true };
    assert_eq!(step_pick(&mut s, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(), vec![PickEffect::SkipWarmFrame]);
    assert_eq!(step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::DeferSoftware]);

    // 2. NeedsGpu arrives BEFORE worker inspects the software adapter -> RunWarmFrame then SwitchToGpu.
    let mut s = PickState::Pending { defer_software: true };
    assert!(step_pick(&mut s, PickEvent::NeedsGpu).is_empty());
    assert_eq!(step_pick(&mut s, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(), vec![PickEffect::RunWarmFrame]);
    assert_eq!(step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::SwitchToGpu]);

    // 3. Hardware adapter under idle defer -> RunWarmFrame then SwitchToGpu.
    let mut s = PickState::Pending { defer_software: true };
    assert_eq!(step_pick(&mut s, PickEvent::AdapterFound { software: false }).into_iter().collect::<Vec<_>>(), vec![PickEffect::RunWarmFrame]);
    assert_eq!(step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::SwitchToGpu]);
}

#[test]
fn needs_gpu_after_skipped_warm_frame_must_not_switch_to_unwarmed_software_gpu() {
    use std::sync::{Arc, Barrier};
    use std::sync::atomic::AtomicUsize;

    let pick = Arc::new(Pick::new(true));
    let warm_runs = Arc::new(AtomicUsize::new(0));
    let skipped = Arc::new(Barrier::new(2));
    let after_needs_gpu = Arc::new(Barrier::new(2));

    let (p_bg, w_bg, b1, b2) = (pick.clone(), warm_runs.clone(), skipped.clone(), after_needs_gpu.clone());
    let worker = std::thread::spawn(move || {
        // Worker finds software adapter while defer==true, skips warm_frame.
        if p_bg.step(PickEvent::AdapterFound { software: true }).into_iter().any(|e| e == PickEffect::RunWarmFrame) {
            w_bg.fetch_add(1, Ordering::Relaxed);
        }
        b1.wait();
        b2.wait();
    });

    // UI thread waits until worker has skipped warm_frame, then NeedsGpu arrives before gpu_ready.
    skipped.wait();
    for _ in pick.step(PickEvent::NeedsGpu) {}
    after_needs_gpu.wait();
    worker.join().unwrap();

    // gpu_ready MUST NOT switch to the unwarmed software GPU; it emits RestartForWarmFrame so
    // the worker runs warm_frame off-thread before switching.
    let ready_effects: Vec<_> = pick.step(PickEvent::Ready).into_iter().collect();
    assert_eq!(ready_effects, vec![PickEffect::RestartForWarmFrame]);
    assert_eq!(warm_runs.load(Ordering::Relaxed), 0);

    // Follow-up restart (start_gpu(false)): runs warm_frame off-thread, then SwitchToGpu.
    let restart = Pick::new(false);
    if restart.step(PickEvent::AdapterFound { software: true }).into_iter().any(|e| e == PickEffect::RunWarmFrame) {
        warm_runs.fetch_add(1, Ordering::Relaxed);
    }
    assert_eq!(restart.step(PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::SwitchToGpu]);
    assert_eq!(warm_runs.load(Ordering::Relaxed), 1);
}

#[test]
fn opaque_second_window_ignores_pooled_software_gpu_under_auto_automatic() {
    use rune_gpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, VirtualGpu};

    // Opaque second window when gpu_pool holds a software GPU (from a transparent window or
    // earlier NeedsGpu window): stays on CpuPainter under Auto + Automatic.
    assert!(CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));

    // Pinned adapter (WGPU_ADAPTER_NAME): reuses pooled software GPU (bit-identical).
    assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(Cpu)));

    // Hardware GPUs in gpu_pool: reuses pooled hardware GPU (bit-identical).
    for hw in [IntegratedGpu, DiscreteGpu, VirtualGpu] {
        assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(hw)), "{hw:?}");
        assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(hw)), "{hw:?} pinned");
    }

    // CpuFirst::Gpu stays off a live software pool GPU under Automatic, and reuses hardware or pinned GPUs.
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
    assert!(!CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(Cpu)));
    assert!(!CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(DiscreteGpu)));

    // Transparent windows, own GPU, CpuFirst::Off, and CpuFirst::Only remain unchanged.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        for policy in [Policy::Automatic, Policy::Pinned] {
            for pool in [None, Some(Cpu), Some(DiscreteGpu)] {
                assert!(!mode.opens_on_cpu_with_pool(policy, true, false, pool), "transparent {mode:?} {policy:?} {pool:?}");
                assert!(!mode.opens_on_cpu_with_pool(policy, false, true, pool), "has_gpu {mode:?} {policy:?} {pool:?}");
            }
        }
    }
    assert!(!CpuFirst::Off.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(!CpuFirst::Off.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
    assert!(CpuFirst::Only.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(DiscreteGpu)));
    assert!(CpuFirst::Only.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
}

#[test]
fn building_slow_deadline_fires_once_and_never_spins() {
    use std::time::Duration;

    let t0 = crate::time::now();
    let (mut mode, _) = building_at(false, t0);

    // Before BUILD_SLOW: deadline schedules a wake at t0 + BUILD_SLOW and watch_step does nothing.
    assert_eq!(mode.handover_deadline(t0), Some(t0 + BUILD_SLOW));
    let just_before = t0 + BUILD_SLOW - Duration::from_millis(1);
    assert_eq!(mode.handover_deadline(just_before), Some(t0 + BUILD_SLOW));
    assert_eq!(mode.watch_step(just_before, true, false), WatchAction::None);

    // At BUILD_SLOW: watch_step emits MarkBuildSlow once, and deadline stops waking the loop.
    let at_limit = t0 + BUILD_SLOW;
    assert_eq!(mode.handover_deadline(at_limit), None);
    assert_eq!(mode.watch_step(at_limit, true, false), WatchAction::MarkBuildSlow);
    assert_eq!(mode.handover_deadline(t0), None, "once slow is logged, no further deadline is armed");
    assert_eq!(
        mode.watch_step(at_limit + Duration::from_secs(30), true, false),
        WatchAction::None,
        "slow mark must fire only once",
    );
}

#[test]
fn waiting_retry_and_idle_modes_preserve_deadlines_and_watch_actions() {
    use std::time::Duration;

    let t0 = crate::time::now();
    let retry_at = t0 + Duration::from_secs(30);
    let (cpu, _) = Cpu::fake(false);
    let mut waiting = SurfaceMode::Cpu { cpu, job: GpuJob::Waiting { tries: 1, retry_at: Some(retry_at) } };

    // Before retry_at: deadline is retry_at; watch_step waits.
    assert_eq!(waiting.handover_deadline(t0), Some(retry_at));
    assert_eq!(waiting.watch_step(t0, true, false), WatchAction::None);

    // At retry_at: starts retry only once frame 1 is ready.
    assert_eq!(waiting.handover_deadline(retry_at), None);
    assert_eq!(waiting.watch_step(retry_at, false, false), WatchAction::None);
    assert_eq!(waiting.watch_step(retry_at, true, false), WatchAction::StartRetry);

    // Waiting with no retry_at, SoftwareDeferred, Failed, and Gpu have no deadline or action.
    for job in [GpuJob::Waiting { tries: 0, retry_at: None }, GpuJob::SoftwareDeferred, GpuJob::Failed] {
        let (cpu, _) = Cpu::fake(false);
        let mut mode = SurfaceMode::Cpu { cpu, job };
        assert_eq!(mode.handover_deadline(t0), None);
        assert_eq!(mode.watch_step(t0, true, true), WatchAction::None);
    }
    let mut gpu = SurfaceMode::Gpu;
    assert_eq!(gpu.handover_deadline(t0), None);
    assert_eq!(gpu.watch_step(t0, true, true), WatchAction::None);
}

#[test]
fn handing_lost_gpu_triggers_failure_while_healthy_handing_stays_quiet() {
    let t0 = crate::time::now();
    let (mut mode, _) = building_at(false, t0);
    assert_eq!(mode.switch(), Some(1));
    assert_eq!(mode.handover_deadline(t0), None);

    // Healthy GPU during SurfaceMode::Handing does not interrupt handover.
    assert_eq!(mode.watch_step(t0, true, false), WatchAction::None);
    // Lost GPU during SurfaceMode::Handing triggers FailLostHanding with the try count.
    assert_eq!(mode.watch_step(t0, true, true), WatchAction::FailLostHanding { tries: 1 });

    // Post-reattach check respects Terminal vs Recover policies.
    assert_eq!(check_attached_gpu(false, false), AttachedGpuCheck::Healthy);
    assert_eq!(check_attached_gpu(false, true), AttachedGpuCheck::Healthy);
    assert_eq!(check_attached_gpu(true, false), AttachedGpuCheck::LostRecover);
    assert_eq!(check_attached_gpu(true, true), AttachedGpuCheck::LostTerminal);
}

#[test]
fn hardware_only_no_hardware_adapter_defers_cleanly_and_restarts_when_needs_gpu_races() {
    // 1. Idle hardware-only probe finds only software adapters before request_device:
    //    NoHardwareAdapter transitions directly to Deferred -> gpu_ready emits DeferSoftware
    //    without requiring a warmed device in the slot.
    let mut s = PickState::Pending { defer_software: true };
    assert!(step_pick(&mut s, PickEvent::NoHardwareAdapter).is_empty());
    assert_eq!(s, PickState::Deferred { needs_gpu_arrived: false });
    assert_eq!(
        step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::DeferSoftware],
    );

    // 2. NeedsGpu arrives BEFORE NoHardwareAdapter finishes on the idle hardware-only worker:
    //    no software device was created, so gpu_ready MUST restart with software allowed
    //    (RestartForWarmFrame) instead of failing or switching to a missing device.
    let mut s = PickState::Pending { defer_software: true };
    assert!(step_pick(&mut s, PickEvent::NeedsGpu).is_empty());
    assert_eq!(s, PickState::Pending { defer_software: false });
    assert!(step_pick(&mut s, PickEvent::NoHardwareAdapter).is_empty());
    assert_eq!(s, PickState::Deferred { needs_gpu_arrived: true });
    assert_eq!(
        step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::RestartForWarmFrame],
    );

    // 3. NoHardwareAdapter finishes BEFORE NeedsGpu arrives, before gpu_ready runs:
    //    also emits RestartForWarmFrame so follow-up start_gpu(false) builds and warms software.
    let mut s = PickState::Pending { defer_software: true };
    assert!(step_pick(&mut s, PickEvent::NoHardwareAdapter).is_empty());
    assert!(step_pick(&mut s, PickEvent::NeedsGpu).is_empty());
    assert_eq!(
        step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::RestartForWarmFrame],
    );

    // 4. Explicit restart (defer_software == false) permits software, runs warm_frame, and switches.
    let mut s = PickState::Pending { defer_software: false };
    assert_eq!(
        step_pick(&mut s, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::RunWarmFrame],
    );
    assert_eq!(
        step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::SwitchToGpu],
    );
}

#[test]
fn cosmetic_needs_gpu_keeps_software_deferred_and_only_on_cpu_while_hardware_and_hard_promote() {
    use crate::render::cpu_boot::NeedsGpu;
    use crate::window::cpu_first::{CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint, NeedsGpuPolicy};

    // 1. Confirmed software-only (SoftwareDeferred) and explicit CpuFirst::Only:
    // cosmetic modifiers paint degraded on frame 1 and mid-session with ZERO lavapipe handover.
    for reason in [NeedsGpu::TurnedLayer, NeedsGpu::LayerBlur, NeedsGpu::ScrollFadeBlur, NeedsGpu::LayerMotionBlur, NeedsGpu::LayerDropShadow, NeedsGpu::BackdropBlur] {
        for ready in [false, true] {
            let expected = NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu };
            assert_eq!(CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, ready, reason), expected);
            assert_eq!(CpuFirst::Only.needs_gpu_policy(Policy::Automatic, CpuGpuState::Waiting, ready, reason), expected);
        }
    }

    // 2. While an automatic idle hardware probe is Building (PickState::Pending { defer_software: true }):
    // a mid-session cosmetic modifier returns PaintDegraded + ProbeHardwareOnly and does NOT send
    // PickEvent::NeedsGpu, so software adapters still defer (0 handovers) while hardware still promotes!
    let mid_cosmetic = CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::Building, true, NeedsGpu::TurnedLayer);
    assert_eq!(mid_cosmetic, NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::ProbeHardwareOnly });

    let mut sw_pick = PickState::Pending { defer_software: defers_software(CpuFirst::Auto, Policy::Automatic) };
    // Cosmetic ProbeHardwareOnly leaves sw_pick untouched -> lavapipe defers cleanly to SoftwareDeferred.
    assert_eq!(step_pick(&mut sw_pick, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(), vec![PickEffect::SkipWarmFrame]);
    assert_eq!(step_pick(&mut sw_pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::DeferSoftware]);

    let mut hw_pick = PickState::Pending { defer_software: defers_software(CpuFirst::Auto, Policy::Automatic) };
    // Same ProbeHardwareOnly on a hardware GPU -> RunWarmFrame then SwitchToGpu (promotes once).
    assert_eq!(step_pick(&mut hw_pick, PickEvent::AdapterFound { software: false }).into_iter().collect::<Vec<_>>(), vec![PickEffect::RunWarmFrame]);
    assert_eq!(step_pick(&mut hw_pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::SwitchToGpu]);

    // 3. Hard blockers (NativeSurface, LayerMask, ElementShader, Effect) still escalate under Auto
    // (sending PickEvent::NeedsGpu -> RunWarmFrame -> SwitchToGpu), AND paint degraded mid-session
    // on Linux instead of freezing the window while lavapipe builds!
    for hard in [NeedsGpu::NativeSurface, NeedsGpu::LayerMask, NeedsGpu::ElementShader, NeedsGpu::Effect] {
        let mid_hard = CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, true, hard);
        assert_eq!(mid_hard, NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::EscalateAllowSoftware }, "{hard:?}");
        let f1_hard = CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, false, hard);
        assert_eq!(f1_hard, NeedsGpuPolicy { paint: NeedsGpuPaint::WaitForGpu, escalation: NeedsGpuEscalation::EscalateAllowSoftware }, "{hard:?}");

        let mut hard_pick = PickState::Pending { defer_software: true };
        assert!(step_pick(&mut hard_pick, PickEvent::NeedsGpu).is_empty());
        assert_eq!(step_pick(&mut hard_pick, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(), vec![PickEffect::RunWarmFrame]);
        assert_eq!(step_pick(&mut hard_pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::SwitchToGpu]);
    }

    // 4. Policy::Pinned (WGPU_ADAPTER_NAME) and CpuFirst::Off escalate allowing software, while
    // CpuFirst::Gpu + Policy::Automatic probes hardware only for cosmetic modifiers.
    assert_eq!(
        CpuFirst::Auto.needs_gpu_policy(Policy::Pinned, CpuGpuState::Waiting, true, NeedsGpu::LayerBlur).escalation,
        NeedsGpuEscalation::EscalateAllowSoftware,
    );
    assert_eq!(
        CpuFirst::Gpu.needs_gpu_policy(Policy::Pinned, CpuGpuState::Waiting, true, NeedsGpu::LayerBlur).escalation,
        NeedsGpuEscalation::EscalateAllowSoftware,
    );
    assert_eq!(
        CpuFirst::Gpu.needs_gpu_policy(Policy::Automatic, CpuGpuState::Waiting, true, NeedsGpu::LayerBlur).escalation,
        NeedsGpuEscalation::ProbeHardwareOnly,
    );
    assert_eq!(
        CpuFirst::Off.needs_gpu_policy(Policy::Automatic, CpuGpuState::Waiting, true, NeedsGpu::LayerBlur).escalation,
        NeedsGpuEscalation::EscalateAllowSoftware,
    );
}

#[test]
fn cpu_first_gpu_defers_software_under_automatic_and_hands_over_when_pinned_or_hard_needs_gpu() {
    use crate::render::cpu_boot::NeedsGpu;
    use crate::window::cpu_first::{CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint, NeedsGpuPolicy};

    // Opens opaque window on CPU first (unlike CpuFirst::Off) and owes background GPU handover.
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(!CpuFirst::Off.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(CpuFirst::Gpu.gpu_owed(true));
    assert!(!CpuFirst::Gpu.gpu_owed(false));

    // Idle handover with software adapter (lavapipe/llvmpipe) under Policy::Automatic: defers cleanly.
    let defer = defers_software(CpuFirst::Gpu, Policy::Automatic);
    assert!(defer, "CpuFirst::Gpu + Policy::Automatic must defer software adapters");
    let mut pick = PickState::Pending { defer_software: defer };
    assert_eq!(
        step_pick(&mut pick, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::SkipWarmFrame],
    );
    assert_eq!(
        step_pick(&mut pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::DeferSoftware],
    );

    // Policy::Pinned and hard NeedsGpu escalation still warm and switch to the software GPU.
    let mut pinned_pick = PickState::Pending { defer_software: defers_software(CpuFirst::Gpu, Policy::Pinned) };
    assert_eq!(
        step_pick(&mut pinned_pick, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::RunWarmFrame],
    );
    assert_eq!(
        step_pick(&mut pinned_pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::SwitchToGpu],
    );
    let mut hard_pick = PickState::Pending { defer_software: defer };
    assert!(step_pick(&mut hard_pick, PickEvent::NeedsGpu).is_empty());
    assert_eq!(
        step_pick(&mut hard_pick, PickEvent::AdapterFound { software: true }).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::RunWarmFrame],
    );
    assert_eq!(
        step_pick(&mut hard_pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::SwitchToGpu],
    );

    // If GPU initialization fails permanently, stays alive gracefully on CpuPainter.
    let (cpu, sent) = Cpu::fake(false);
    let mut mode = SurfaceMode::Cpu { cpu, job: GpuJob::Failed };
    assert!(mode.cpu_draws());
    assert!(cpu_frame(&mut mode, Event::Redraw));
    assert_eq!(sent.load(Ordering::Relaxed), 1);
    assert_eq!(
        CpuFirst::Gpu.needs_gpu_policy(Policy::Automatic, CpuGpuState::Failed, true, NeedsGpu::LayerBlur),
        NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu },
    );
}

#[test]
fn nvidia_kepler_nvk_defers_under_automatic_handover_only() {
    use crate::gpu::pick::policy_for_adapter_name;
    use crate::gpu::present_policy::NVIDIA_VENDOR_ID;
    use crate::gpu::{AdapterInfo, Backend, DeviceType};

    let make = |backend: Backend, device: u32, name: &str, driver: &str| AdapterInfo {
        name: name.into(),
        vendor: NVIDIA_VENDOR_ID,
        device,
        driver: driver.into(),
        ..AdapterInfo::new(DeviceType::DiscreteGpu, backend)
    };

    for (device, name) in [
        (0x0FC6, "NVIDIA GeForce GTX 650 (NVK GK107)"),
        (0x1180, "NVIDIA GeForce GTX 680 (NVK GK104)"),
        (0x11C0, "NVIDIA GeForce GTX 660 (NVK GK106)"),
        (0x1004, "NVIDIA GeForce GTX 780 (NVK GK110)"),
        (0x128B, "NVIDIA GeForce GT 710 (NVK GK208B)"),
    ] {
        let kepler = make(Backend::Vulkan, device, name, "Vulkan");
        assert!(should_defer_adapter(&kepler), "expected defer for {name}");
        assert!(should_defer_handover(CpuFirst::Auto, Policy::Automatic, &kepler));
        assert!(should_defer_handover(CpuFirst::Gpu, Policy::Automatic, &kepler));
    }

    let gtx650_nvk = make(Backend::Vulkan, 0x0FC6, "NVIDIA GeForce GTX 650 (NVK GK107)", "Vulkan");
    // Explicit WGPU_ADAPTER_NAME pin and CpuFirst::Off / CpuFirst::Only do not defer idle handover.
    let pinned = policy_for_adapter_name(Some("GTX 650"));
    assert_eq!(pinned, Policy::Pinned);
    assert!(!should_defer_handover(CpuFirst::Auto, pinned, &gtx650_nvk));
    assert!(!should_defer_handover(CpuFirst::Gpu, pinned, &gtx650_nvk));
    assert!(!should_defer_handover(CpuFirst::Off, Policy::Automatic, &gtx650_nvk));
    assert!(!should_defer_handover(CpuFirst::Only, Policy::Automatic, &gtx650_nvk));

    // Proprietary NVIDIA driver and non-Vulkan backends on GK107 stay enabled.
    let gtx650_prop = make(Backend::Vulkan, 0x0FC6, "NVIDIA GeForce GTX 650", "NVIDIA");
    let gtx650_dx12 = make(Backend::Dx12, 0x0FC6, "NVIDIA GeForce GTX 650 (NVK GK107)", "NVK");
    assert!(!should_defer_handover(CpuFirst::Auto, Policy::Automatic, &gtx650_prop));
    assert!(!should_defer_handover(CpuFirst::Auto, Policy::Automatic, &gtx650_dx12));

    // Maxwell and newer GPUs on NVK are never deferred.
    for (device, name) in [
        (0x1340, "NVIDIA GeForce 830M (NVK GM108)"),
        (0x1380, "NVIDIA GeForce GTX 750 Ti (NVK GM107)"),
        (0x1B06, "NVIDIA GeForce GTX 1080 Ti (NVK GP102)"),
        (0x1E04, "NVIDIA GeForce RTX 2080 Ti (NVK TU102)"),
        (0x2206, "NVIDIA GeForce RTX 3080 (NVK GA102)"),
        (0x2C05, "NVIDIA GeForce RTX 5070 Ti (NVK GB203)"),
    ] {
        let newer = make(Backend::Vulkan, device, name, "Vulkan");
        assert!(!should_defer_handover(CpuFirst::Auto, Policy::Automatic, &newer), "must not defer {name}");
    }

    // Automatic handover state machine skips warm frame and defers Kepler NVK; pinned switches.
    let mut auto_pick = PickState::Pending { defer_software: defers_software(CpuFirst::Auto, Policy::Automatic) };
    let deferred = should_defer_adapter(&gtx650_nvk);
    assert_eq!(step_pick(&mut auto_pick, PickEvent::AdapterFound { software: deferred }).into_iter().collect::<Vec<_>>(), vec![PickEffect::SkipWarmFrame]);
    assert_eq!(step_pick(&mut auto_pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::DeferSoftware]);

    let mut pinned_pick = PickState::Pending { defer_software: defers_software(CpuFirst::Auto, pinned) };
    assert_eq!(step_pick(&mut pinned_pick, PickEvent::AdapterFound { software: deferred }).into_iter().collect::<Vec<_>>(), vec![PickEffect::RunWarmFrame]);
    assert_eq!(step_pick(&mut pinned_pick, PickEvent::Ready).into_iter().collect::<Vec<_>>(), vec![PickEffect::SwitchToGpu]);
}

#[test]
fn no_adapter_emits_terminal_effect_even_if_needs_gpu_races_and_respects_policy() {
    for defer_software in [true, false] {
        let mut s = PickState::Pending { defer_software };
        assert!(step_pick(&mut s, PickEvent::NoAdapter).is_empty());
        assert_eq!(s, PickState::NoAdapter);
        assert_eq!(
            step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
            vec![PickEffect::NoAdapter],
        );
    }

    // NeedsGpu arriving before or after NoAdapter still reports NoAdapter (no software adapter exists).
    let mut s = PickState::Pending { defer_software: true };
    assert!(step_pick(&mut s, PickEvent::NeedsGpu).is_empty());
    assert!(step_pick(&mut s, PickEvent::NoAdapter).is_empty());
    assert_eq!(s, PickState::NoAdapter);
    assert_eq!(
        step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::NoAdapter],
    );

    let mut s = PickState::Pending { defer_software: true };
    assert!(step_pick(&mut s, PickEvent::NoAdapter).is_empty());
    assert!(step_pick(&mut s, PickEvent::NeedsGpu).is_empty());
    assert_eq!(s, PickState::NoAdapter);
    assert_eq!(
        step_pick(&mut s, PickEvent::Ready).into_iter().collect::<Vec<_>>(),
        vec![PickEffect::NoAdapter],
    );

    // Automatic policy fails permanently on try 1; pinned adapter overrides stay on the retry path.
    assert!(no_adapter_is_permanent(Policy::Automatic));
    assert!(!no_adapter_is_permanent(Policy::Pinned));
}
