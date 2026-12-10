//! Focused unit tests for RDP/session/device surface recovery: multi-cycle attach/detach/resize
//! transitions, `0x0` suspended state, DirectComposition generation invalidation and ordered
//! teardown, opaque automatic WARP HWND fallback without changing transparency or pinning,
//! bounded retries, and cancellation on window close.

use std::time::Duration;

use super::gpu::{DcompHandoverPlan, dcomp_handover_plan, should_fallback_create_to_warp_hwnd};
use super::recovery::{
    HandoverStatus, ReattachTargetInput, ReattachTargetPlan, RecoveryGate, RevalidateAction,
    decide_session_revalidate, plan_reattach_target, recovery_gate,
    should_fallback_reattach_to_warp_hwnd,
};
use crate::gpu::fallback::{GpuMode, Policy};
use crate::window::surface::win::{SURFACE_BACKOFF, SURFACE_TRIES, SurfaceRetries, SurfaceStep};

fn adapter_info(
    backend: wgpu::Backend,
    device_type: wgpu::DeviceType,
    vendor: u32,
    device: u32,
    name: &str,
) -> wgpu::AdapterInfo {
    wgpu::AdapterInfo {
        name: name.into(),
        vendor,
        device,
        ..wgpu::AdapterInfo::new(device_type, backend)
    }
}

/// Deterministic model of one Windows HWND's DirectComposition target, swap-chain surface,
/// dependent materials/video layers, and bounded recovery state across attach/detach/resize cycles.
struct FakeRecoveryHarness {
    next_generation: u64,
    active_targets_on_hwnd: usize,
    peak_targets_on_hwnd: usize,
    live_surfaces: usize,
    live_materials: usize,
    live_video_layers: usize,
    teardown_log: Vec<&'static str>,
    handover: Option<HandoverStatus>,
    handover_committed: bool,
    lost_handover_topmost: Option<bool>,
    surface_ok: bool,
    gpu_lost: bool,
    transparent: bool,
    resize_sync: bool,
    composition_topmost: bool,
    policy: Policy,
    env_swapchain: Option<wgpu::Dx12SwapchainKind>,
    inner_size: (u32, u32),
    minimized: bool,
    finished: bool,
    retries: SurfaceRetries,
    target_rebuilds: usize,
    visual_reuses: usize,
}

impl FakeRecoveryHarness {
    fn new(transparent: bool, resize_sync: bool, composition_topmost: bool) -> Self {
        let mut h = Self {
            next_generation: 1,
            active_targets_on_hwnd: 0,
            peak_targets_on_hwnd: 0,
            live_surfaces: 0,
            live_materials: 0,
            live_video_layers: 0,
            teardown_log: Vec::new(),
            handover: None,
            handover_committed: false,
            lost_handover_topmost: None,
            surface_ok: true,
            gpu_lost: false,
            transparent,
            resize_sync,
            composition_topmost,
            policy: Policy::Automatic,
            env_swapchain: None,
            inner_size: (1280, 800),
            minimized: false,
            finished: false,
            retries: SurfaceRetries::for_mode(GpuMode::Hardware),
            target_rebuilds: 0,
            visual_reuses: 0,
        };
        let topmost = transparent && composition_topmost;
        h.create_target(topmost);
        h.handover_committed = true;
        h.live_surfaces = 1;
        h.live_materials = usize::from(transparent);
        h.live_video_layers = 1;
        h
    }

    fn create_target(&mut self, topmost: bool) {
        assert_eq!(
            self.active_targets_on_hwnd, 0,
            "must never create a second DirectComposition target for the same HWND"
        );
        let generation = self.next_generation;
        self.next_generation += 1;
        self.active_targets_on_hwnd += 1;
        self.peak_targets_on_hwnd = self.peak_targets_on_hwnd.max(self.active_targets_on_hwnd);
        self.handover = Some(HandoverStatus { valid: true, topmost, generation });
        self.handover_committed = false;
        self.target_rebuilds += 1;
        self.teardown_log.push("create_handover");
    }

    fn drop_target(&mut self) {
        if self.handover.take().is_some() {
            assert_eq!(self.live_materials, 0, "materials must release before Handover drops");
            assert_eq!(self.live_video_layers, 0, "video layers must release before Handover drops");
            assert_eq!(self.live_surfaces, 0, "surface must drop before Handover drops");
            self.active_targets_on_hwnd -= 1;
            self.handover_committed = false;
            self.teardown_log.push("drop_handover");
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.inner_size = (width, height);
        // Mere surface resize on a live surface reuses the existing valid visual without churn.
        if width > 0 && height > 0 && self.surface_ok && !self.gpu_lost {
            assert!(self.handover.as_ref().is_none_or(|h| h.valid));
        }
    }

    fn lose_composition_device(&mut self) {
        if let Some(handover) = self.handover.as_mut() {
            handover.valid = false;
        }
        self.gpu_lost = true;
    }

    fn session_revalidate(&mut self) -> RevalidateAction {
        let handover_valid = self.handover.is_none_or(|h| h.valid);
        let action = decide_session_revalidate(
            self.finished,
            true,
            false,
            false,
            self.minimized,
            self.inner_size,
            self.gpu_lost,
            handover_valid,
            self.surface_ok && self.live_surfaces > 0,
        );
        match action {
            RevalidateAction::Ignore | RevalidateAction::KeepHealthy => {}
            RevalidateAction::SuspendUntilNonZero => {
                if self.gpu_lost || !handover_valid {
                    self.surface_ok = false;
                }
            }
            RevalidateAction::InvalidateAndRedraw => {
                self.surface_ok = false;
            }
        }
        action
    }

    fn recover_step(
        &mut self,
        now: crate::time::Instant,
        dwm_ready: bool,
        commit_ok: bool,
        close_mid_recovery: bool,
    ) -> bool {
        let needs_recovery = self.gpu_lost
            || !self.surface_ok
            || self.live_surfaces == 0
            || self.handover.is_some_and(|h| !h.valid);
        if !needs_recovery {
            return true;
        }
        match recovery_gate(self.finished, true, self.minimized, self.inner_size) {
            RecoveryGate::Cancelled => return false,
            RecoveryGate::Suspended => {
                self.surface_ok = false;
                return false;
            }
            RecoveryGate::Proceed => {}
        }
        let mode = match self.retries.attempt(now, self.policy, true) {
            SurfaceStep::Replace { mode, .. } => mode,
            SurfaceStep::GiveUp => return false,
        };
        // Ordered teardown: dependent materials -> video layers -> surface -> old Handover.
        self.teardown_log.clear();
        if self.live_materials > 0 {
            self.live_materials = 0;
            self.teardown_log.push("release_materials");
        }
        if self.live_video_layers > 0 {
            self.live_video_layers = 0;
            self.teardown_log.push("release_video_layers");
        }
        if self.live_surfaces > 0 {
            self.live_surfaces = 0;
            self.teardown_log.push("drop_surface");
        }

        let desired = dcomp_handover_plan(
            self.transparent,
            false,
            self.resize_sync,
            self.composition_topmost,
            true,
            wgpu::Dx12SwapchainKind::DxgiFromVisual,
        );
        let plan = plan_reattach_target(ReattachTargetInput {
            mode,
            transparent: self.transparent,
            policy: self.policy,
            env_swapchain: self.env_swapchain,
            swapchain_kind: wgpu::Dx12SwapchainKind::DxgiFromVisual,
            existing_handover: self.handover,
            lost_handover_topmost: self.lost_handover_topmost,
            desired_handover: desired,
        });
        match plan {
            ReattachTargetPlan::ReuseHandover => {
                self.visual_reuses += 1;
                self.handover_committed = false;
            }
            ReattachTargetPlan::ReconstructHandover { drop_existing, topmost } => {
                if drop_existing {
                    self.drop_target();
                }
                self.lost_handover_topmost = Some(topmost);
                if !dwm_ready {
                    self.retries.note_replace_failed(now);
                    self.surface_ok = false;
                    return false;
                }
                self.create_target(topmost);
            }
            ReattachTargetPlan::WarpHwndFallback { drop_existing }
            | ReattachTargetPlan::PlainHwnd { drop_existing } => {
                if drop_existing {
                    self.drop_target();
                }
                self.lost_handover_topmost = None;
            }
        }
        if close_mid_recovery {
            self.finished = true;
            // Cancelled mid-recovery: drop any newly created uncommitted target cleanly.
            if self.handover.is_some() && !self.handover_committed {
                self.drop_target();
            }
            return false;
        }
        self.live_surfaces = 1;
        self.gpu_lost = false;
        self.surface_ok = true;
        self.lost_handover_topmost = None;
        // First valid present commits `Rebinding -> Handed`; commit failure invalidates generation.
        if self.handover.is_some() {
            if commit_ok {
                self.handover_committed = true;
                self.teardown_log.push("commit_on_first_present");
            } else {
                if let Some(handover) = self.handover.as_mut() {
                    handover.valid = false;
                }
                self.surface_ok = false;
                return false;
            }
        }
        self.live_materials = usize::from(self.transparent);
        self.live_video_layers = usize::from(self.handover.is_some());
        true
    }
}

#[test]
fn twenty_attach_detach_resize_cycles_recover_cleanly_without_target_leaks() {
    let mut harness = FakeRecoveryHarness::new(false, true, false);
    let mut now = crate::time::now();
    let mut prev_gen = harness.handover.expect("initial handover").generation;
    assert_eq!(harness.active_targets_on_hwnd, 1);

    for cycle in 0..24u64 {
        // 1. Steady-state resize while healthy reuses the exact same visual and generation.
        let before_rebuilds = harness.target_rebuilds;
        harness.resize(1280 + (cycle as u32) * 16, 720 + (cycle as u32) * 8);
        assert_eq!(harness.target_rebuilds, before_rebuilds, "mere resize must not recreate visual");
        assert_eq!(harness.handover.expect("valid handover").generation, prev_gen);

        // 2. Healthy session lock/unlock revalidation keeps the device untouched.
        assert_eq!(harness.session_revalidate(), RevalidateAction::KeepHealthy);
        assert_eq!(harness.target_rebuilds, before_rebuilds);

        // 3. RDP detach shrinks window to 0x0 and invalidates composition device.
        harness.lose_composition_device();
        harness.resize(0, 0);
        assert_eq!(harness.session_revalidate(), RevalidateAction::SuspendUntilNonZero);
        assert!(!harness.recover_step(now, true, true, false), "0x0 must suspend without recovering");
        assert_eq!(harness.retries.failures(now), 0, "0x0 suspension must not consume retry budget");

        // 4. RDP attach restores non-zero size -> revalidation triggers ordered recovery.
        harness.resize(1920, 1080);
        assert_eq!(harness.session_revalidate(), RevalidateAction::InvalidateAndRedraw);
        assert!(harness.recover_step(now, true, true, false), "cycle {cycle} must recover");
        assert_eq!(
            harness.teardown_log,
            [
                "release_video_layers",
                "drop_surface",
                "drop_handover",
                "create_handover",
                "commit_on_first_present",
            ],
            "cycle {cycle} must release dependent layers and surface before old handover drops"
        );
        let next_gen = harness.handover.expect("reconstructed handover").generation;
        assert!(next_gen > prev_gen, "reconstructed handover must advance generation");
        prev_gen = next_gen;
        assert_eq!(harness.active_targets_on_hwnd, 1);
        assert_eq!(harness.peak_targets_on_hwnd, 1, "HWND must never hold two targets at once");
        assert_eq!(harness.live_surfaces, 1);
        assert!(harness.handover_committed);

        // Advance past the forgiveness window between cycles so long-lived sessions never exhaust retries.
        now += crate::gpu::fallback::FORGIVE_LOSS;
    }
}

#[test]
fn valid_visual_is_reused_on_surface_only_recovery_and_commit_failure_invalidates_generation() {
    let mut harness = FakeRecoveryHarness::new(false, true, false);
    let now = crate::time::now();
    let gen1 = harness.handover.expect("initial handover").generation;

    // Surface lost without composition device loss -> reuse still-valid visual (same generation).
    harness.surface_ok = false;
    assert!(harness.recover_step(now, true, true, false));
    assert_eq!(harness.visual_reuses, 1);
    assert_eq!(harness.handover.expect("reused handover").generation, gen1);
    assert_eq!(harness.active_targets_on_hwnd, 1);

    // If first-present commit fails on the reused visual, generation is invalidated and the next
    // recovery tears down and constructs a fresh generation instead of wedging in Handed.
    harness.surface_ok = false;
    assert!(!harness.recover_step(now + Duration::from_secs(1), true, false, false));
    assert!(!harness.handover.expect("invalidated handover").valid);
    assert!(!harness.surface_ok);

    assert!(harness.recover_step(now + Duration::from_secs(2), true, true, false));
    let gen2 = harness.handover.expect("fresh handover").generation;
    assert!(gen2 > gen1, "failed commit must force new generation on next recovery");
    assert!(harness.handover_committed);
    assert_eq!(harness.peak_targets_on_hwnd, 1);
}

#[test]
fn opaque_automatic_warp_fallback_drops_handover_without_altering_transparency_or_pinning() {
    let visual = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    let hwnd = wgpu::Dx12SwapchainKind::DxgiFromHwnd;
    let dead_handover = Some(HandoverStatus { valid: false, topmost: false, generation: 3 });
    let live_handover = Some(HandoverStatus { valid: true, topmost: false, generation: 3 });

    // 1. Opaque + Automatic + Software drops any existing handover (dead or live) before HWND WARP.
    for existing in [dead_handover, live_handover] {
        assert_eq!(
            plan_reattach_target(ReattachTargetInput {
                mode: GpuMode::Software,
                transparent: false,
                policy: Policy::Automatic,
                env_swapchain: None,
                swapchain_kind: visual,
                existing_handover: existing,
                lost_handover_topmost: None,
                desired_handover: DcompHandoverPlan::Create { topmost: false },
            }),
            ReattachTargetPlan::WarpHwndFallback { drop_existing: true },
        );
    }

    // 2. Transparent window NEVER drops into plain HWND WARP (preserves transparency and topmost slot).
    assert_eq!(
        plan_reattach_target(ReattachTargetInput {
            mode: GpuMode::Software,
            transparent: true,
            policy: Policy::Automatic,
            env_swapchain: None,
            swapchain_kind: visual,
            existing_handover: Some(HandoverStatus { valid: false, topmost: true, generation: 2 }),
            lost_handover_topmost: None,
            desired_handover: DcompHandoverPlan::Create { topmost: true },
        }),
        ReattachTargetPlan::ReconstructHandover { drop_existing: true, topmost: true },
    );

    // 3. Pinned adapter policy NEVER silently switches to plain HWND WARP.
    assert_eq!(
        plan_reattach_target(ReattachTargetInput {
            mode: GpuMode::Software,
            transparent: false,
            policy: Policy::Pinned,
            env_swapchain: None,
            swapchain_kind: visual,
            existing_handover: dead_handover,
            lost_handover_topmost: None,
            desired_handover: DcompHandoverPlan::Create { topmost: false },
        }),
        ReattachTargetPlan::ReconstructHandover { drop_existing: true, topmost: false },
    );

    // 4. Explicit WGPU_DX12_PRESENTATION_SYSTEM=visual override is honored.
    assert_eq!(
        plan_reattach_target(ReattachTargetInput {
            mode: GpuMode::Software,
            transparent: false,
            policy: Policy::Automatic,
            env_swapchain: Some(visual),
            swapchain_kind: visual,
            existing_handover: dead_handover,
            lost_handover_topmost: None,
            desired_handover: DcompHandoverPlan::Create { topmost: false },
        }),
        ReattachTargetPlan::ReconstructHandover { drop_existing: true, topmost: false },
    );

    // 5. Explicit hwnd swapchain kind drops any handover cleanly.
    assert_eq!(
        plan_reattach_target(ReattachTargetInput {
            mode: GpuMode::Hardware,
            transparent: false,
            policy: Policy::Automatic,
            env_swapchain: Some(hwnd),
            swapchain_kind: hwnd,
            existing_handover: live_handover,
            lost_handover_topmost: None,
            desired_handover: DcompHandoverPlan::None,
        }),
        ReattachTargetPlan::PlainHwnd { drop_existing: true },
    );

    // 6. Remembered topmost slot is preserved across failed DWM reconstruction retries.
    assert_eq!(
        plan_reattach_target(ReattachTargetInput {
            mode: GpuMode::Hardware,
            transparent: false,
            policy: Policy::Automatic,
            env_swapchain: None,
            swapchain_kind: visual,
            existing_handover: None,
            lost_handover_topmost: Some(false),
            desired_handover: DcompHandoverPlan::None,
        }),
        ReattachTargetPlan::ReconstructHandover { drop_existing: false, topmost: false },
    );

    // 7. Post-pick WARP HWND helpers guard transparency, pinning, terminal policy, and hardware GPUs.
    let warp = adapter_info(wgpu::Backend::Dx12, wgpu::DeviceType::Cpu, 0x1414, 0x008C, "Microsoft Basic Render Driver");
    let hw = adapter_info(wgpu::Backend::Dx12, wgpu::DeviceType::DiscreteGpu, 0x10DE, 0x2684, "RTX");
    assert!(should_fallback_reattach_to_warp_hwnd(false, Policy::Automatic, None, true, &warp));
    assert!(!should_fallback_reattach_to_warp_hwnd(true, Policy::Automatic, None, true, &warp));
    assert!(!should_fallback_reattach_to_warp_hwnd(false, Policy::Pinned, None, true, &warp));
    assert!(!should_fallback_reattach_to_warp_hwnd(false, Policy::Automatic, Some(visual), true, &warp));
    assert!(!should_fallback_reattach_to_warp_hwnd(false, Policy::Automatic, None, true, &hw));

    assert!(should_fallback_create_to_warp_hwnd(false, false, true, Policy::Automatic, None, &warp));
    assert!(!should_fallback_create_to_warp_hwnd(true, false, true, Policy::Automatic, None, &warp));
    assert!(!should_fallback_create_to_warp_hwnd(false, true, true, Policy::Automatic, None, &warp));
    assert!(!should_fallback_create_to_warp_hwnd(false, false, true, Policy::Pinned, None, &warp));
    assert!(!should_fallback_create_to_warp_hwnd(false, false, true, Policy::Automatic, Some(visual), &warp));
    assert!(!should_fallback_create_to_warp_hwnd(false, false, true, Policy::Automatic, None, &hw));
}

#[test]
fn zero_size_suspended_bounded_retries_and_cancellation_on_close() {
    let t0 = crate::time::now();

    // 1. Recovery gate classifies close as Cancelled and 0x0 / minimized as Suspended.
    assert_eq!(recovery_gate(true, true, false, (1280, 800)), RecoveryGate::Cancelled);
    assert_eq!(recovery_gate(false, false, false, (1280, 800)), RecoveryGate::Cancelled);
    assert_eq!(recovery_gate(false, true, true, (1280, 800)), RecoveryGate::Suspended);
    assert_eq!(recovery_gate(false, true, false, (0, 800)), RecoveryGate::Suspended);
    assert_eq!(recovery_gate(false, true, false, (1280, 0)), RecoveryGate::Suspended);
    assert_eq!(recovery_gate(false, true, false, (0, 0)), RecoveryGate::Suspended);
    assert_eq!(recovery_gate(false, true, false, (1280, 800)), RecoveryGate::Proceed);

    // 2. Bounded retries: failed DWM reconstruction exhausts hardware -> switches to WARP HWND ->
    //    gives up cleanly without leaking targets or spinning forever.
    let mut harness = FakeRecoveryHarness::new(false, true, false);
    harness.lose_composition_device();
    for i in 0..SURFACE_TRIES {
        let at = t0 + SURFACE_BACKOFF * u32::from(i);
        assert!(!harness.recover_step(at, false, true, false));
        assert_eq!(harness.active_targets_on_hwnd, 0, "failed DWM retry must not leak a target");
    }
    assert_eq!(harness.retries.mode(), Some(GpuMode::Hardware));
    // Next attempt switches automatically to opaque WARP HWND and recovers even while DWM is down!
    let at_sw = t0 + SURFACE_BACKOFF * u32::from(SURFACE_TRIES);
    assert!(harness.recover_step(at_sw, false, true, false));
    assert_eq!(harness.retries.mode(), Some(GpuMode::Software));
    assert_eq!(harness.active_targets_on_hwnd, 0, "opaque automatic WARP uses plain HWND");
    assert_eq!(harness.live_surfaces, 1);

    // Bounded software exhaustion eventually yields GiveUp.
    let mut bounded = SurfaceRetries::for_mode(GpuMode::Software);
    for i in 0..SURFACE_TRIES {
        assert_eq!(
            bounded.attempt(t0 + SURFACE_BACKOFF * u32::from(i), Policy::Automatic, true),
            SurfaceStep::Replace { mode: GpuMode::Software, switched_to_software: false },
        );
    }
    assert_eq!(
        bounded.attempt(t0 + SURFACE_BACKOFF * u32::from(SURFACE_TRIES), Policy::Automatic, true),
        SurfaceStep::GiveUp,
    );

    // 3. Cancellation on window close aborts recovery cleanly with zero leaked targets.
    let mut closing = FakeRecoveryHarness::new(true, false, true);
    closing.lose_composition_device();
    assert!(!closing.recover_step(t0, true, true, true));
    assert_eq!(closing.active_targets_on_hwnd, 0, "close cancellation must drop uncommitted target");
    assert_eq!(closing.live_surfaces, 0);
    assert_eq!(closing.live_materials, 0);
    assert_eq!(closing.session_revalidate(), RevalidateAction::Ignore);
}

#[test]
fn session_revalidation_never_recreates_healthy_devices_and_respects_suspension() {
    // Healthy GPU + valid handover + configured surface -> KeepHealthy (no recreation).
    assert_eq!(
        decide_session_revalidate(false, true, false, false, false, (1280, 720), false, true, true),
        RevalidateAction::KeepHealthy,
    );
    // Lost GPU or invalid handover or unconfigured surface -> InvalidateAndRedraw.
    assert_eq!(
        decide_session_revalidate(false, true, false, false, false, (1280, 720), true, true, true),
        RevalidateAction::InvalidateAndRedraw,
    );
    assert_eq!(
        decide_session_revalidate(false, true, false, false, false, (1280, 720), false, false, true),
        RevalidateAction::InvalidateAndRedraw,
    );
    assert_eq!(
        decide_session_revalidate(false, true, false, false, false, (1280, 720), false, true, false),
        RevalidateAction::InvalidateAndRedraw,
    );
    // 0x0 or minimized -> SuspendUntilNonZero.
    assert_eq!(
        decide_session_revalidate(false, true, false, false, true, (1280, 720), true, false, false),
        RevalidateAction::SuspendUntilNonZero,
    );
    assert_eq!(
        decide_session_revalidate(false, true, false, false, false, (0, 0), true, false, false),
        RevalidateAction::SuspendUntilNonZero,
    );
    // Closed, missing window, CPU-drawn, or terminal-latched -> Ignore.
    assert_eq!(
        decide_session_revalidate(true, true, false, false, false, (1280, 720), true, false, false),
        RevalidateAction::Ignore,
    );
    assert_eq!(
        decide_session_revalidate(false, false, false, false, false, (1280, 720), true, false, false),
        RevalidateAction::Ignore,
    );
    assert_eq!(
        decide_session_revalidate(false, true, true, false, false, (1280, 720), true, false, false),
        RevalidateAction::Ignore,
    );
    assert_eq!(
        decide_session_revalidate(false, true, false, true, false, (1280, 720), true, false, false),
        RevalidateAction::Ignore,
    );
}

#[cfg(target_os = "windows")]
#[test]
fn win32_session_change_classifier_maps_attach_detach_lock_unlock() {
    use crate::platform::win32::session_lock::{SessionChange, classify_session_change};

    assert_eq!(classify_session_change(0x1), Some(SessionChange::Attached));
    assert_eq!(classify_session_change(0x2), Some(SessionChange::Detached));
    assert_eq!(classify_session_change(0x3), Some(SessionChange::Attached));
    assert_eq!(classify_session_change(0x4), Some(SessionChange::Detached));
    assert_eq!(classify_session_change(0x7), Some(SessionChange::Locked));
    assert_eq!(classify_session_change(0x8), Some(SessionChange::Unlocked));
    assert_eq!(classify_session_change(0x9), None);

    assert!(SessionChange::Attached.should_revalidate_surface());
    assert!(SessionChange::Unlocked.should_revalidate_surface());
    assert!(!SessionChange::Detached.should_revalidate_surface());
    assert!(!SessionChange::Locked.should_revalidate_surface());
}