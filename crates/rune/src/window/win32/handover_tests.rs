#[cfg(target_os = "windows")]
use super::warm_frame;
#[cfg(target_os = "windows")]
use crate::render::{Gpu, Instance, KIND_RECT, NO_CLIP, Renderer};

#[cfg(target_os = "windows")]
fn rect_instance() -> Instance {
    Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        radii: [0.0; 4],
        fill: [0.5, 0.25, 0.125, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

/// A pre-warmed `Bgra8Unorm` renderer (`render/warm.rs` `FORMAT`) handed to a window whose swap
/// chain target is `Bgra8UnormSrgb` (`srgb_blend == false`) must switch its pipeline format
/// before `warm_frame` draws, or wgpu rejects the render pass with a validation error; likewise
/// for a parked `Bgra8UnormSrgb` renderer handed to a `Bgra8Unorm` (`srgb_blend == true`) window,
/// and `srgb_blend` must match the window's mode even when the format already agrees.
#[cfg(target_os = "windows")]
#[test]
fn warm_frame_rebuilds_renderer_for_target_format() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let instances = [rect_instance()];
    for (initial, target, srgb) in [
        (rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8UnormSrgb, false),
        (rune_gpu::TextureFormat::Bgra8UnormSrgb, rune_gpu::TextureFormat::Bgra8Unorm, true),
        (rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8Unorm, true),
        (rune_gpu::TextureFormat::Bgra8UnormSrgb, rune_gpu::TextureFormat::Bgra8UnormSrgb, false),
    ] {
        let mut renderer = Renderer::new(&gpu.device, initial);
        let scope = gpu.device.push_error_scope(rune_gpu::ErrorFilter::Validation);
        warm_frame(&gpu, &mut renderer, target, srgb, (32, 32), &instances);
        let error = rune_core::task::block_on(scope.pop());
        assert!(error.is_none(), "warm_frame({initial:?} -> {target:?}, srgb={srgb}) hit validation error: {error:?}");
        assert_eq!(renderer.format(), target);
        assert_eq!(renderer.srgb_blend(), srgb);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdapterEnv {
    Hardware(rune_gpu::DeviceType),
    SoftwareOnly,
    HeadlessWarp0x1414,
    NonD3d12Fallback,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct FakeCounters {
    d3d12_devices: usize,
    swapchains: usize,
    shader_compiles: usize,
    committed: bool,
}

/// Off-screen simulation of the Windows idle -> prepare -> NeedsGpu handover state machine,
/// driving the exact production policy helpers in `win32::handover` and `rune_gpu::pick`.
fn simulate_handover(
    env: AdapterEnv,
    mode: crate::window::CpuFirst,
    policy: crate::gpu::fallback::Policy,
    needs_gpu_event: Option<(bool /* first_frame_ready */, crate::render::cpu_boot::NeedsGpu)>,
) -> (FakeCounters, &'static str, Option<super::NeedsGpuPolicy>) {
    use crate::gpu::pick::{WARP_DEVICE_ID, WARP_VENDOR_ID, has_hardware_dxgi_in};

    let dxgi_list: Vec<(u32, u32, bool)> = match env {
        AdapterEnv::Hardware(_) => vec![(0x10DE, 0x2C05, false), (WARP_VENDOR_ID, WARP_DEVICE_ID, true)],
        AdapterEnv::SoftwareOnly => vec![(WARP_VENDOR_ID, WARP_DEVICE_ID, true)],
        AdapterEnv::HeadlessWarp0x1414 => vec![
            (WARP_VENDOR_ID, WARP_DEVICE_ID, false),
            (WARP_VENDOR_ID, WARP_DEVICE_ID, true),
        ],
        AdapterEnv::NonD3d12Fallback => vec![(0x1AB8, 0x4005, false), (WARP_VENDOR_ID, WARP_DEVICE_ID, true)],
    };
    let picked_device_type = match env {
        AdapterEnv::Hardware(dt) => dt,
        AdapterEnv::SoftwareOnly | AdapterEnv::HeadlessWarp0x1414 | AdapterEnv::NonD3d12Fallback => {
            rune_gpu::DeviceType::Cpu
        }
    };

    let mut counters = FakeCounters::default();
    let mut job_state = "waiting";

    // Idle turn after frame 1 (plain frame).
    if needs_gpu_event.is_none() || needs_gpu_event.is_some_and(|(ready, _)| ready) {
        match super::idle_handover_action(mode, policy, true, || Some(has_hardware_dxgi_in(&dxgi_list))) {
            super::IdleHandover::Skip => {}
            super::IdleHandover::DeferSoftware => {
                job_state = "software_deferred";
            }
            super::IdleHandover::Start { defer_software, .. } => {
                counters.d3d12_devices += 1;
                if super::should_defer_prepared_adapter(defer_software, picked_device_type) {
                    job_state = "software_deferred";
                } else {
                    counters.swapchains += 1;
                    counters.shader_compiles += 1;
                    counters.committed = true;
                    job_state = "handed";
                }
            }
        }
    }

    let mut frame_policy = None;
    if let Some((first_frame_ready, reason)) = needs_gpu_event
        && job_state != "handed"
    {
        let gpu_state = match job_state {
            "software_deferred" => super::CpuGpuState::SoftwareDeferred,
            _ => super::CpuGpuState::Waiting,
        };
        let decision = super::win32_needs_gpu_decision(
            mode,
            policy,
            gpu_state,
            first_frame_ready,
            reason,
            || Some(has_hardware_dxgi_in(&dxgi_list)),
        );
        if decision.defer_software_now {
            job_state = "software_deferred";
        }
        frame_policy = Some(decision.policy);
        match decision.policy.escalation {
            super::NeedsGpuEscalation::StayOnCpu | super::NeedsGpuEscalation::GpuUnavailable => {}
            super::NeedsGpuEscalation::ProbeHardwareOnly => {
                counters.d3d12_devices += 1;
                if super::should_defer_prepared_adapter(true, picked_device_type) {
                    job_state = "software_deferred";
                    // Frame 1 redraws after SoftwareDeferred settles and paints degraded on CPU.
                    if !first_frame_ready {
                        let retry = super::win32_needs_gpu_decision(
                            mode,
                            policy,
                            super::CpuGpuState::SoftwareDeferred,
                            false,
                            reason,
                            || Some(has_hardware_dxgi_in(&dxgi_list)),
                        );
                        frame_policy = Some(retry.policy);
                    }
                } else {
                    counters.swapchains += 1;
                    counters.shader_compiles += 1;
                    counters.committed = true;
                    job_state = "handed";
                }
            }
            super::NeedsGpuEscalation::EscalateAllowSoftware => {
                counters.d3d12_devices += 1;
                assert!(!super::should_defer_prepared_adapter(false, picked_device_type));
                counters.swapchains += 1;
                counters.shader_compiles += 1;
                counters.committed = true;
                job_state = "handed";
            }
        }
    }

    (counters, job_state, frame_policy)
}

#[test]
fn windows_handover_state_machine_matrix_software_deferred_and_hardware_bit_identical() {
    use super::{NeedsGpuEscalation, NeedsGpuPaint, NeedsGpuPolicy};
    use crate::gpu::fallback::Policy;
    use crate::render::cpu_boot::NeedsGpu;
    use crate::window::CpuFirst;

    let cosmetic = [
        NeedsGpu::LayerBlur,
        NeedsGpu::LayerMotionBlur,
        NeedsGpu::ScrollFadeBlur,
        NeedsGpu::LayerDropShadow,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
    ];
    let hard_degradable = [
        NeedsGpu::NativeSurface,
        NeedsGpu::LayerMask,
        NeedsGpu::ElementShader,
        NeedsGpu::Effect,
        NeedsGpu::LinearBlend,
    ];

    // 1. Software-only & headless 0x1414:0x008C under Auto + Automatic:
    // plain and cosmetic-only frames (frame 1 AND mid-session) create 0 D3D12 devices,
    // 0 swapchains, and 0 shader compiles, staying in SoftwareDeferred on degraded CpuPainter.
    for env in [AdapterEnv::SoftwareOnly, AdapterEnv::HeadlessWarp0x1414] {
        let (c, state, policy) = simulate_handover(env, CpuFirst::Auto, Policy::Automatic, None);
        assert_eq!(state, "software_deferred", "{env:?}");
        assert_eq!(c, FakeCounters::default(), "{env:?} must do zero GPU work on plain frames");
        assert_eq!(policy, None);

        for reason in cosmetic {
            for ready in [false, true] {
                let (c, state, p) = simulate_handover(env, CpuFirst::Auto, Policy::Automatic, Some((ready, reason)));
                assert_eq!(state, "software_deferred", "{env:?} {reason:?} ready={ready}");
                assert_eq!(c, FakeCounters::default(), "{env:?} {reason:?} ready={ready} must do zero GPU work");
                assert_eq!(
                    p,
                    Some(NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu }),
                    "{env:?} {reason:?} ready={ready}",
                );
            }
        }

        // Hard degradable blockers: on Windows, mid-session SoftwareDeferred keeps non-NativeSurface
        // blockers on degraded CPU to avoid D3D12 WARP; NativeSurface and non-Windows still escalate.
        for reason in hard_degradable {
            let (c, state, p) = simulate_handover(env, CpuFirst::Auto, Policy::Automatic, Some((true, reason)));
            if cfg!(target_os = "windows") && !matches!(reason, NeedsGpu::NativeSurface) {
                assert_eq!(state, "software_deferred", "{env:?} {reason:?}");
                assert_eq!(c, FakeCounters::default(), "{env:?} {reason:?} must stay off WARP");
                assert_eq!(p, Some(NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu }));
            } else {
                assert_eq!(state, "handed", "{env:?} {reason:?}");
                assert_eq!(
                    p,
                    Some(NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::EscalateAllowSoftware }),
                );
                assert_eq!((c.d3d12_devices, c.swapchains, c.shader_compiles, c.committed), (1, 1, 1, true));
            }

            let (c1, s1, p1) = simulate_handover(env, CpuFirst::Auto, Policy::Automatic, Some((false, reason)));
            assert_eq!(s1, "handed", "{env:?} frame1 {reason:?}");
            assert_eq!(
                p1,
                Some(NeedsGpuPolicy { paint: NeedsGpuPaint::WaitForGpu, escalation: NeedsGpuEscalation::EscalateAllowSoftware }),
            );
            assert!(c1.committed);
        }

        // Non-degradable hard blockers keep previous frame mid-session and hand over to WARP.
        for reason in [NeedsGpu::SlugText, NeedsGpu::OutlineGlyph, NeedsGpu::UnknownKind, NeedsGpu::Target] {
            let (c, state, p) = simulate_handover(env, CpuFirst::Auto, Policy::Automatic, Some((true, reason)));
            assert_eq!(state, "handed", "{env:?} {reason:?}");
            assert_eq!(
                p,
                Some(NeedsGpuPolicy { paint: NeedsGpuPaint::KeepPreviousFrame, escalation: NeedsGpuEscalation::EscalateAllowSoftware }),
            );
            assert!(c.committed);
        }
    }

    // 2. Non-D3D12 virtual adapter falling through to WARP during idle or frame-1 cosmetic probe:
    // aborts before swapchain/shaders, parks in SoftwareDeferred, and paints cosmetic degraded.
    let (c, state, _) = simulate_handover(AdapterEnv::NonD3d12Fallback, CpuFirst::Auto, Policy::Automatic, None);
    assert_eq!(state, "software_deferred");
    assert_eq!((c.swapchains, c.shader_compiles, c.committed), (0, 0, false));
    let (c_f1, s_f1, p_f1) = simulate_handover(
        AdapterEnv::NonD3d12Fallback,
        CpuFirst::Auto,
        Policy::Automatic,
        Some((false, NeedsGpu::LayerBlur)),
    );
    assert_eq!(s_f1, "software_deferred");
    assert_eq!((c_f1.swapchains, c_f1.shader_compiles, c_f1.committed), (0, 0, false));
    assert_eq!(
        p_f1,
        Some(NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu }),
    );

    // 3. Hardware GPUs: bit-identical promotion on plain frames AND frame-1 cosmetic blockers.
    for dt in [rune_gpu::DeviceType::IntegratedGpu, rune_gpu::DeviceType::DiscreteGpu, rune_gpu::DeviceType::VirtualGpu] {
        for policy in [Policy::Automatic, Policy::Pinned] {
            let (c, state, _) = simulate_handover(AdapterEnv::Hardware(dt), CpuFirst::Auto, policy, None);
            assert_eq!(state, "handed", "{dt:?} {policy:?}");
            assert_eq!((c.d3d12_devices, c.swapchains, c.shader_compiles, c.committed), (1, 1, 1, true));
        }
        let (c_cos, s_cos, _) = simulate_handover(
            AdapterEnv::Hardware(dt),
            CpuFirst::Auto,
            Policy::Automatic,
            Some((false, NeedsGpu::TurnedLayer)),
        );
        assert_eq!(s_cos, "handed", "hardware {dt:?} frame-1 cosmetic must still promote");
        assert!(c_cos.committed);
    }

    // 4. Pinned adapter (WGPU_ADAPTER_NAME) and CpuFirst::Off hand over even on WARP;
    // CpuFirst::Gpu + Policy::Automatic defers software WARP at idle (staying on CpuPainter)
    // while still promoting on hardware GPUs, Policy::Pinned, and hard NeedsGpu content.
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(CpuFirst::Gpu.gpu_owed(true));
    assert_eq!(
        CpuFirst::Gpu.needs_gpu_policy(Policy::Automatic, super::CpuGpuState::Failed, true, NeedsGpu::LayerBlur),
        NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu },
    );
    for env in [AdapterEnv::SoftwareOnly, AdapterEnv::HeadlessWarp0x1414, AdapterEnv::NonD3d12Fallback] {
        let (c_pin, s_pin, _) = simulate_handover(env, CpuFirst::Auto, Policy::Pinned, None);
        assert_eq!(s_pin, "handed", "pinned auto {env:?}");
        assert!(c_pin.committed);

        let (c_gpu_pin, s_gpu_pin, _) = simulate_handover(env, CpuFirst::Gpu, Policy::Pinned, None);
        assert_eq!(s_gpu_pin, "handed", "pinned gpu {env:?}");
        assert!(c_gpu_pin.committed);

        let (c_gpu, s_gpu, _) = simulate_handover(env, CpuFirst::Gpu, Policy::Automatic, None);
        assert_eq!(s_gpu, "software_deferred", "automatic gpu must defer software {env:?}");
        assert_eq!((c_gpu.swapchains, c_gpu.shader_compiles, c_gpu.committed), (0, 0, false));

        for hard in [NeedsGpu::NativeSurface, NeedsGpu::ElementShader, NeedsGpu::LayerMask, NeedsGpu::Effect, NeedsGpu::SlugText] {
            let (c_hard, s_hard, _) = simulate_handover(env, CpuFirst::Gpu, Policy::Automatic, Some((true, hard)));
            assert_eq!(s_hard, "handed", "gpu hard NeedsGpu {hard:?} on {env:?} must hand over");
            assert!(c_hard.committed);
        }

        let (c_off, s_off, _) = simulate_handover(env, CpuFirst::Off, Policy::Automatic, None);
        assert_eq!(s_off, "handed", "off {env:?}");
        assert!(c_off.committed);
    }
    let (c_gpu_hw, s_gpu_hw, _) = simulate_handover(AdapterEnv::Hardware(rune_gpu::DeviceType::DiscreteGpu), CpuFirst::Gpu, Policy::Automatic, None);
    assert_eq!(s_gpu_hw, "handed");
    assert!(c_gpu_hw.committed);

    // 5. CpuFirst::Only: stays on CPU with 0 GPU work under Policy::Automatic (even for hard
    // content like NativeSurface, LayerMask, ElementShader, Effect); Policy::Pinned still hands over.
    let (c_only, s_only, _) = simulate_handover(AdapterEnv::Hardware(rune_gpu::DeviceType::DiscreteGpu), CpuFirst::Only, Policy::Automatic, None);
    assert_eq!(s_only, "waiting");
    assert_eq!(c_only, FakeCounters::default());
    for reason in [NeedsGpu::TurnedLayer, NeedsGpu::LayerBlur] {
        for ready in [false, true] {
            let (c_ng, s_ng, p_ng) = simulate_handover(AdapterEnv::SoftwareOnly, CpuFirst::Only, Policy::Automatic, Some((ready, reason)));
            assert_eq!(s_ng, "waiting", "Only {reason:?} ready={ready}");
            assert_eq!(c_ng, FakeCounters::default(), "Only {reason:?} ready={ready} must do zero GPU work");
            assert_eq!(
                p_ng,
                Some(NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu }),
            );
        }
    }
    for hard in [NeedsGpu::NativeSurface, NeedsGpu::LayerMask, NeedsGpu::ElementShader, NeedsGpu::Effect] {
        let (c_hard, s_hard, p_hard) = simulate_handover(AdapterEnv::SoftwareOnly, CpuFirst::Only, Policy::Automatic, Some((true, hard)));
        assert_eq!(s_hard, "waiting", "Only + Automatic hard {hard:?} must stay on CPU");
        assert_eq!(c_hard, FakeCounters::default(), "Only + Automatic hard {hard:?} must do zero GPU work");
        let paint = if matches!(hard, NeedsGpu::NativeSurface) { NeedsGpuPaint::KeepPreviousFrame } else { NeedsGpuPaint::PaintDegraded };
        assert_eq!(p_hard, Some(NeedsGpuPolicy { paint, escalation: NeedsGpuEscalation::GpuUnavailable }));
        let (c_pin, s_pin, _) = simulate_handover(AdapterEnv::SoftwareOnly, CpuFirst::Only, Policy::Pinned, Some((true, hard)));
        assert_eq!(s_pin, "handed", "Only + Pinned hard {hard:?} must still escalate");
        assert!(c_pin.committed);
    }
}

#[test]
fn urgent_needs_gpu_handover_bypasses_quiet_wait_and_skips_degraded_drift() {
    let now = crate::time::now();
    // Normal idle handover while animating defers during QUIET_WAIT (1 s).
    assert!(super::should_defer_quiet_wait(true, true, false, now, now));
    assert!(super::should_defer_quiet_wait(true, true, false, now + std::time::Duration::from_millis(500), now));
    assert!(!super::should_defer_quiet_wait(true, true, false, now + super::QUIET_WAIT, now));
    // At rest: no deferral.
    assert!(!super::should_defer_quiet_wait(true, false, false, now, now));
    // Urgent NeedsGpu handover while animating: 0 ms QUIET_WAIT deferral.
    assert!(!super::should_defer_quiet_wait(true, true, true, now, now));

    // Drift counting runs only when an exact same-scene CPU frame was copied to the window.
    use super::CpuLastFrame;
    assert!(super::should_count_drift(true, CpuLastFrame::Exact));
    for last in [CpuLastFrame::None, CpuLastFrame::Degraded, CpuLastFrame::Held] {
        assert!(!super::should_count_drift(true, last), "shown=true last={last:?}");
    }
    for last in [CpuLastFrame::None, CpuLastFrame::Exact, CpuLastFrame::Degraded, CpuLastFrame::Held] {
        assert!(!super::should_count_drift(false, last), "shown=false last={last:?}");
    }
}

#[test]
fn handover_keeps_previous_cpu_frame_instead_of_painting_degraded_effect_slots() {
    use super::{CpuGpuState, CpuLastFrame, NeedsGpuPaint, should_count_drift, win32_needs_gpu_decision};
    use crate::gpu::fallback::Policy;
    use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
    use crate::render::{Instance, KIND_EFFECT, KIND_RECT, NO_CLIP};
    use crate::window::CpuFirst;

    let all_reasons = [
        NeedsGpu::LinearBlend,
        NeedsGpu::NativeSurface,
        NeedsGpu::SlugText,
        NeedsGpu::LayerBlur,
        NeedsGpu::ElementShader,
        NeedsGpu::LayerMask,
        NeedsGpu::LayerMotionBlur,
        NeedsGpu::ScrollFadeBlur,
        NeedsGpu::LayerDropShadow,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
        NeedsGpu::Effect,
        NeedsGpu::OutlineGlyph,
        NeedsGpu::UnknownKind,
        NeedsGpu::Target,
    ];
    let degradable_reasons = [
        NeedsGpu::LinearBlend,
        NeedsGpu::NativeSurface,
        NeedsGpu::LayerBlur,
        NeedsGpu::ElementShader,
        NeedsGpu::LayerMask,
        NeedsGpu::LayerMotionBlur,
        NeedsGpu::ScrollFadeBlur,
        NeedsGpu::LayerDropShadow,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
        NeedsGpu::Effect,
    ];
    let paint_action = |first_frame_ready: bool, state: CpuGpuState, reason: NeedsGpu| {
        win32_needs_gpu_decision(CpuFirst::Auto, Policy::Automatic, state, first_frame_ready, reason, || Some(true))
            .policy
            .paint
    };

    // Before frame 1 is ready on hardware-capable / HandingOver, every NeedsGpu stays cloaked.
    for reason in all_reasons {
        assert_eq!(paint_action(false, CpuGpuState::Waiting, reason), NeedsGpuPaint::WaitForGpu, "{reason:?}");
        assert_eq!(paint_action(false, CpuGpuState::HandingOver, reason), NeedsGpuPaint::WaitForGpu, "{reason:?}");
    }

    // While handing over (SurfaceMode::HandingOver), every NeedsGpu keeps the previous CPU frame
    // instead of painting degraded output before the GPU commits.
    for reason in all_reasons {
        assert_eq!(
            paint_action(true, CpuGpuState::HandingOver, reason),
            NeedsGpuPaint::KeepPreviousFrame,
            "HandingOver {reason:?}"
        );
    }

    // While still on the CPU (Waiting/Building), degradable features paint degraded live
    // mid-session so the window does not freeze while the GPU builds.
    for reason in degradable_reasons {
        assert_eq!(
            paint_action(true, CpuGpuState::Building, reason),
            NeedsGpuPaint::PaintDegraded,
            "Building {reason:?}"
        );
    }

    // Once GPU startup permanently failed, NativeSurface must never paint blank degraded silently.
    let ns_f1 = win32_needs_gpu_decision(
        CpuFirst::Auto,
        Policy::Automatic,
        CpuGpuState::Failed,
        false,
        NeedsGpu::NativeSurface,
        || Some(false),
    );
    assert!(!ns_f1.defer_software_now);
    assert_eq!(ns_f1.policy.paint, NeedsGpuPaint::Unavailable);
    assert_eq!(ns_f1.policy.escalation, super::NeedsGpuEscalation::GpuUnavailable);
    let ns_mid = win32_needs_gpu_decision(
        CpuFirst::Auto,
        Policy::Automatic,
        CpuGpuState::Failed,
        true,
        NeedsGpu::NativeSurface,
        || Some(false),
    );
    assert!(!ns_mid.defer_software_now);
    assert_eq!(ns_mid.policy.paint, NeedsGpuPaint::KeepPreviousFrame);
    assert_eq!(ns_mid.policy.escalation, super::NeedsGpuEscalation::GpuUnavailable);

    // End-to-end CpuPainter check: frame 1 paints solid content, frame 2 swaps to a compositor
    // effect slot during handover. Holding the previous frame keeps frame 1's pixels intact
    // (0 blank pixels), skips drift comparison, and still allows degraded painting if handover
    // later falls back to SurfaceMode::Cpu.
    let size = (16, 16);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = crate::text::Atlas::new();
    let images = crate::pixels::ImageAtlas::default();
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 16 * 16 * 4];

    let frame1 = [Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        radii: [0.0; 4],
        fill: [1.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }];
    let scene1 = Scene::new(&frame1, &atlas, &images, size, clear).compositor(true);
    painter.paint(&scene1, &mut Target::new(&mut buf, size.0, size.1)).expect("frame 1 paints on CPU");
    assert_eq!(&buf[0..4], &[0, 0, 255, 255], "frame 1 painted opaque red in BGRA");

    let frame2 = [Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        radii: [0.0; 4],
        fill: [0.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }];
    let scene2 = Scene::new(&frame2, &atlas, &images, size, clear).compositor(true);
    let err = painter.paint(&scene2, &mut Target::new(&mut buf, size.0, size.1)).unwrap_err();
    assert_eq!(err, NeedsGpu::Effect);
    assert_eq!(paint_action(true, CpuGpuState::HandingOver, err), NeedsGpuPaint::KeepPreviousFrame);
    // Buffer still holds frame 1's red pixels (not cleared to blank black) and skips drift count.
    assert_eq!(&buf[0..4], &[0, 0, 255, 255]);
    assert!(!should_count_drift(true, CpuLastFrame::Held));

    // If handover fails back to SurfaceMode::Cpu (Building/Failed), degraded paint resumes.
    assert_eq!(paint_action(true, CpuGpuState::Building, err), NeedsGpuPaint::PaintDegraded);
    painter
        .paint(&scene2.degraded(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("degraded fallback paints after handover fallback");
    assert_eq!(&buf[0..4], &[0, 0, 0, 255]);
    assert!(!should_count_drift(true, CpuLastFrame::Degraded));
}

#[test]
fn a_paused_hand_over_outlives_the_finish_limit_and_resumes_once_input_stops() {
    use super::{FINISH_LIMIT, NUDGE_EVERY, QUIET_WAIT, WaitingTurn, waiting_turn};
    use std::time::Duration;
    let t0 = crate::time::now();

    // Input keeps coming for 10 s: `since` follows each input, and the hand-over waits (nudging
    // as before) and never fails.
    let mut since = t0;
    let mut nudged = None;
    for ms in (0..=10_000).step_by(16) {
        let now = t0 + Duration::from_millis(ms);
        since = now;
        match waiting_turn(now, since, nudged, true, true) {
            WaitingTurn::Fail | WaitingTurn::Resume => panic!("a hand-over paused for input gave way at {ms} ms"),
            WaitingTurn::Nudge => nudged = Some(now),
            WaitingTurn::Wait => {}
        }
    }
    // The input stops, the window goes on animating: never a failure, past the finish limit too,
    // while input is still waiting; with none waiting, it resumes `QUIET_WAIT` after the last.
    for after in [Duration::ZERO, QUIET_WAIT, FINISH_LIMIT, FINISH_LIMIT * 4] {
        assert_ne!(waiting_turn(since + after, since, None, true, true), WaitingTurn::Fail, "{after:?}");
        assert_ne!(waiting_turn(since + after, since, None, true, true), WaitingTurn::Resume, "{after:?}");
    }
    assert_eq!(waiting_turn(since + QUIET_WAIT - Duration::from_millis(1), since, None, true, false), WaitingTurn::Nudge);
    assert_eq!(waiting_turn(since + QUIET_WAIT - Duration::from_millis(1), since, Some(since + QUIET_WAIT - NUDGE_EVERY), true, false), WaitingTurn::Wait);
    assert_eq!(waiting_turn(since + QUIET_WAIT, since, Some(since + QUIET_WAIT), true, false), WaitingTurn::Resume);
    assert_eq!(waiting_turn(since + FINISH_LIMIT * 2, since, None, true, false), WaitingTurn::Resume);
}

#[test]
fn an_unpaused_hand_over_waits_nudges_and_fails_as_on_dev() {
    use super::{FINISH_LIMIT, NUDGE_EVERY, WaitingTurn, waiting_turn};
    use std::time::Duration;
    // The turn before paused counted, for a hand-over not paused.
    // differs from dev: dev took this turn for a paused hand-over too, failing it 5 s after its
    // last input; a paused one now never fails and resumes `QUIET_WAIT` after its input stops.
    fn reference(now: crate::time::Instant, since: crate::time::Instant, nudged: Option<crate::time::Instant>) -> WaitingTurn {
        if now >= since + FINISH_LIMIT { return WaitingTurn::Fail; }
        if now < nudged.unwrap_or(since) + NUDGE_EVERY { return WaitingTurn::Wait; }
        WaitingTurn::Nudge
    }
    let since = crate::time::now();
    let offsets = [0, 1, 50, 99, 100, 101, 1_000, 4_899, 4_900, 4_999, 5_000, 5_001, 10_000];
    for &now in &offsets {
        let now = since + Duration::from_millis(now);
        for nudged in std::iter::once(None).chain(offsets.iter().map(|&n| Some(since + Duration::from_millis(n)))) {
            for input_pending in [false, true] {
                assert_eq!(waiting_turn(now, since, nudged, false, input_pending), reference(now, since, nudged), "{:?} {nudged:?} {input_pending}", now - since);
            }
        }
    }
}

#[test]
fn opaque_second_window_ignores_software_gpu_in_pool_under_auto_automatic() {
    use crate::gpu::fallback::Policy;
    use crate::window::CpuFirst;
    use rune_gpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, VirtualGpu};

    // Opaque second window on software-only machine whose transparent window/overlay populated
    // gpu_pool with WARP (DeviceType::Cpu): stays on CpuPainter under Auto + Automatic.
    assert!(CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));

    // Pinned WARP (WGPU_ADAPTER_NAME): bit-identical reuse of pooled GPU.
    assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(Cpu)));

    // Hardware GPUs in gpu_pool: bit-identical reuse of pooled hardware GPU.
    for hw in [IntegratedGpu, DiscreteGpu, VirtualGpu] {
        assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(hw)), "{hw:?}");
        assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(hw)), "{hw:?} pinned");
    }

    // CpuFirst::Gpu stays off a live WARP pool GPU under Policy::Automatic, and reuses it when pinned.
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
    assert!(!CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(Cpu)));

    // Transparent windows and overlays always open on GPU regardless of mode/policy/pool.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        for policy in [Policy::Automatic, Policy::Pinned] {
            for pool in [None, Some(Cpu), Some(DiscreteGpu)] {
                assert!(!mode.opens_on_cpu_with_pool(policy, true, false, pool), "transparent {mode:?} {policy:?} {pool:?}");
            }
        }
    }

    // CpuFirst::Off never opens on CPU; CpuFirst::Only always opens opaque windows on CPU.
    assert!(!CpuFirst::Off.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(!CpuFirst::Off.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
    assert!(CpuFirst::Only.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(DiscreteGpu)));
    assert!(CpuFirst::Only.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
}

#[test]
fn vrr_alpha_mode_premultiplies_initial_nvidia_directcomposition_only() {
    use super::{vrr_alpha_mode, vrr_guard};
    use rune_gpu::CompositeAlphaMode::{Inherit, Opaque, PostMultiplied, PreMultiplied};

    // NVIDIA (0x10DE) with a DirectComposition surface that supports PreMultiplied:
    // select PreMultiplied up front so the initial swap chain never starts opaque (`Auto`).
    assert!(vrr_guard(0x10DE));
    assert_eq!(vrr_alpha_mode(0x10DE, Some(PreMultiplied)), Some(PreMultiplied));

    // Plain HWND swap chains (None) or non-PreMultiplied modes stay untouched even on NVIDIA.
    for supports in [None, Some(Opaque), Some(PostMultiplied), Some(Inherit)] {
        assert_eq!(vrr_alpha_mode(0x10DE, supports), None, "NVIDIA {supports:?}");
    }

    // Non-NVIDIA adapters (Intel, AMD, WARP) never pay DWM premultiplied blend overhead.
    for vendor in [0x8086, 0x1002, 0x1414, 0x0000] {
        assert!(!vrr_guard(vendor), "vendor {vendor:#x}");
        assert_eq!(vrr_alpha_mode(vendor, Some(PreMultiplied)), None, "vendor {vendor:#x}");
    }
}

#[test]
fn hold_premultiplied_covers_transparent_windows_and_nvidia_vrr_guard() {
    use super::hold_premultiplied;
    use rune_gpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};

    // Transparent DirectComposition windows hold PreMultiplied on every GPU vendor so
    // VideoLayers never tries to downgrade them back to Opaque after OPAQUE_AFTER.
    for vendor in [0x10DE, 0x1002, 0x8086, 0x1414, 0x0000] {
        assert!(hold_premultiplied(true, vendor, PreMultiplied), "transparent {vendor:#x}");
        for mode in [Auto, Opaque, PostMultiplied, Inherit] {
            assert!(!hold_premultiplied(true, vendor, mode), "transparent {vendor:#x} {mode:?}");
        }
    }

    // Opaque windows hold PreMultiplied only on NVIDIA adapters (vrr_guard) configured PreMultiplied.
    assert!(hold_premultiplied(false, 0x10DE, PreMultiplied));
    for mode in [Auto, Opaque, PostMultiplied, Inherit] {
        assert!(!hold_premultiplied(false, 0x10DE, mode), "opaque NVIDIA {mode:?}");
    }
    for vendor in [0x1002, 0x8086, 0x1414, 0x0000] {
        assert!(!hold_premultiplied(false, vendor, PreMultiplied), "opaque {vendor:#x}");
    }
}

#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[test]
fn dx12_swapchain_flags_omit_allow_tearing_for_vsynced_modes() {
    use rune_gpu::win_com::{
        DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    };
    use rune_gpu::dx12::swapchain_flags;

    let waitable = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    let tearing = DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;

    for mode in [rune_gpu::PresentMode::Fifo, rune_gpu::PresentMode::Mailbox] {
        assert_eq!(swapchain_flags(true, mode), waitable, "tearing supported, {mode:?}");
        assert_eq!(swapchain_flags(false, mode), waitable, "tearing unsupported, {mode:?}");
    }
    assert_eq!(
        swapchain_flags(true, rune_gpu::PresentMode::Immediate),
        waitable | tearing,
        "Immediate sets ALLOW_TEARING when supported"
    );
    assert_eq!(
        swapchain_flags(false, rune_gpu::PresentMode::Immediate),
        waitable,
        "Immediate omits ALLOW_TEARING when unsupported"
    );
}

#[test]
fn prepare_panic_maps_to_failed_outcome_without_unwinding() {
    use super::{PrepareResult, run_prepare_guarded};

    assert_eq!(run_prepare_guarded(|| PrepareResult::Ready(7u32)), PrepareResult::Ready(7));
    assert_eq!(
        run_prepare_guarded(|| PrepareResult::<u32>::SoftwareDeferred),
        PrepareResult::SoftwareDeferred,
    );
    assert_eq!(
        run_prepare_guarded(|| PrepareResult::<u32>::Failed("no adapter".into())),
        PrepareResult::Failed("no adapter".into()),
    );

    assert_eq!(
        run_prepare_guarded::<u32>(|| panic!("driver surface panic")),
        PrepareResult::Failed("the GPU thread panicked: driver surface panic".into()),
    );
    assert_eq!(
        run_prepare_guarded::<u32>(|| panic!("{}", String::from("owned prepare panic"))),
        PrepareResult::Failed("the GPU thread panicked: owned prepare panic".into()),
    );
    assert_eq!(
        run_prepare_guarded::<u32>(|| std::panic::panic_any(404u16)),
        PrepareResult::Failed("the GPU thread panicked".into()),
    );
}

#[test]
fn count_drift_uses_dib_dimensions_when_smaller_or_larger_than_readback() {
    use super::measure_handover_drift;

    // CPU DIB (4x3, stride 16 = 48 bytes) smaller than GPU readback (8x6, row 256 = 1536 bytes),
    // modelling a concurrent resize on the handover frame: must compare only the 4x3 overlap
    // without indexing past dib_bytes.
    let mut dib_small = vec![0x20u8; 4 * 3 * 4];
    dib_small[0] = 0x25; // diff of 5 on one channel at (0, 0)
    let gpu_large = vec![0x20u8; 256 * 6];
    let drift_small = measure_handover_drift(&dib_small, (4, 3), 16, &gpu_large, (8, 6), 256);
    assert_eq!(drift_small.pixels, 12);
    assert_eq!(drift_small.differ, 1);
    assert_eq!(drift_small.over_two, 1);
    assert_eq!(drift_small.max, 5);

    // Normal case: monitor-capacited CPU DIB (16x12, stride 64) larger than GPU readback (6x4).
    let dib_large = vec![0x40u8; 16 * 12 * 4];
    let gpu_small = vec![0x40u8; 256 * 4];
    let drift_large = measure_handover_drift(&dib_large, (16, 12), 64, &gpu_small, (6, 4), 256);
    assert_eq!(drift_large.pixels, 24);
    assert_eq!(drift_large.differ, 0);
    assert_eq!(drift_large.max, 0);
}

#[test]
fn warp_hwnd_handover_policy_skips_dcomp_only_for_automatic_warp_without_visual_override() {
    use super::{
        should_prefer_warp_hwnd_handover, should_retry_warp_on_hwnd,
        should_start_warp_hwnd_directly,
    };
    use crate::gpu::fallback::Policy;
    use rune_gpu::{AdapterInfo, Backend, DeviceType, Dx12SwapchainKind};

    // Automatic selection prefers HWND for WARP unless WGPU_DX12_PRESENTATION_SYSTEM=visual.
    assert!(should_prefer_warp_hwnd_handover(Policy::Automatic, None));
    assert!(should_prefer_warp_hwnd_handover(Policy::Automatic, Some(Dx12SwapchainKind::DxgiFromHwnd)));
    assert!(!should_prefer_warp_hwnd_handover(Policy::Automatic, Some(Dx12SwapchainKind::DxgiFromVisual)));

    // Pinned adapter (WGPU_ADAPTER_NAME) never triggers automatic WARP HWND swap.
    assert!(!should_prefer_warp_hwnd_handover(Policy::Pinned, None));
    assert!(!should_prefer_warp_hwnd_handover(Policy::Pinned, Some(Dx12SwapchainKind::DxgiFromHwnd)));
    assert!(!should_prefer_warp_hwnd_handover(Policy::Pinned, Some(Dx12SwapchainKind::DxgiFromVisual)));

    // Direct HWND start applies only when escalating out of SoftwareDeferred on DxgiFromVisual.
    assert!(should_start_warp_hwnd_directly(true, Dx12SwapchainKind::DxgiFromVisual, Policy::Automatic, None));
    assert!(!should_start_warp_hwnd_directly(false, Dx12SwapchainKind::DxgiFromVisual, Policy::Automatic, None));
    assert!(!should_start_warp_hwnd_directly(true, Dx12SwapchainKind::DxgiFromHwnd, Policy::Automatic, Some(Dx12SwapchainKind::DxgiFromHwnd)));
    assert!(!should_start_warp_hwnd_directly(true, Dx12SwapchainKind::DxgiFromVisual, Policy::Automatic, Some(Dx12SwapchainKind::DxgiFromVisual)));
    assert!(!should_start_warp_hwnd_directly(true, Dx12SwapchainKind::DxgiFromVisual, Policy::Pinned, None));

    let warp = AdapterInfo {
        name: "Microsoft Basic Render Driver".into(),
        vendor: 0x1414,
        device: 0x008C,
        driver: "10.0.19041.3636".into(),
        ..AdapterInfo::new(DeviceType::Cpu, Backend::Dx12)
    };
    assert!(should_retry_warp_on_hwnd(true, true, &warp));
    assert!(!should_retry_warp_on_hwnd(false, true, &warp));
    assert!(!should_retry_warp_on_hwnd(true, false, &warp));

    // Modern Intel Xe/Arc, NVIDIA, AMD, and Intel Haswell hardware GPUs stay on DirectComposition.
    for (vendor, device, name, driver) in [
        (0x8086, 0x9A49, "Intel(R) Iris(R) Xe Graphics", "31.0.101.5590"),
        (0x8086, 0x0412, "Intel(R) HD Graphics 4600", "20.19.15.5126"),
        (0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", "32.0.15.6636"),
        (0x1002, 0x744C, "AMD Radeon RX 7900 XTX", "32.0.11037.4004"),
    ] {
        let hw = AdapterInfo {
            name: name.into(),
            vendor,
            device,
            driver: driver.into(),
            ..AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Dx12)
        };
        assert!(!should_retry_warp_on_hwnd(true, true, &hw), "{name} must keep DirectComposition");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn hardware_only_prepare_policy_defers_no_hardware_adapter() {
    use super::{PrepareResult, prepare_setup_error, should_pick_hardware_only};
    use crate::gpu::fallback::{Failure, Policy};
    use crate::render::{SurfaceSetupError, surface_setup::SurfaceSetupFailure};

    assert!(should_pick_hardware_only(true, Policy::Automatic));
    assert!(!should_pick_hardware_only(false, Policy::Automatic));
    assert!(!should_pick_hardware_only(true, Policy::Pinned));
    assert!(!should_pick_hardware_only(false, Policy::Pinned));

    let no_hw = || SurfaceSetupFailure::NoHardwareAdapter("tier 1 only".into());
    assert_eq!(prepare_setup_error::<()>(true, no_hw(), |_| unreachable!()), PrepareResult::SoftwareDeferred);
    assert_eq!(prepare_setup_error::<()>(false, no_hw(), |_| unreachable!()), PrepareResult::Failed("tier 1 only".into()));

    let real = SurfaceSetupFailure::Error(SurfaceSetupError { kind: Failure::DeviceCreate, message: "boom".into() });
    assert_eq!(prepare_setup_error::<()>(true, real, |e| format!("wrapped: {}", e.message)), PrepareResult::Failed("wrapped: boom".into()));

    // Exhausted fallback preserves genuine hardware errors instead of collapsing them to NoHardwareAdapter.
    use crate::render::surface_setup::fallback::exhausted_fallback_failure;
    for kind in [Failure::ShaderRejected, Failure::SurfaceRefused, Failure::DeviceLost] {
        let err = exhausted_fallback_failure(true, false, true, kind, "hw failed".into());
        assert_eq!(err, SurfaceSetupFailure::Error(SurfaceSetupError { kind, message: "hw failed".into() }), "{kind:?}");
        assert_eq!(prepare_setup_error::<()>(true, err, |e| e.message), PrepareResult::Failed("hw failed".into()), "{kind:?}");
    }
    assert_eq!(
        exhausted_fallback_failure(true, false, false, Failure::DeviceCreate, "only warp".into()),
        SurfaceSetupFailure::NoHardwareAdapter("only warp".into()),
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn degraded_paint_failure_reevaluates_escalation_for_actual_blocker() {
    use super::{
        CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint, resolve_win32_needs_gpu_escalation,
        win32_needs_gpu_decision,
    };
    use crate::gpu::fallback::Policy;
    use crate::render::cpu_boot::NeedsGpu;
    use crate::window::CpuFirst;

    // LayerMask (degradable) followed by OutlineGlyph (non-degradable) under Auto + SoftwareDeferred:
    // cached LayerMask decision is StayOnCpu on Windows, so failing degraded paint on OutlineGlyph
    // must re-evaluate to EscalateAllowSoftware rather than reusing StayOnCpu.
    for ready in [false, true] {
        let cached = win32_needs_gpu_decision(
            CpuFirst::Auto, Policy::Automatic, CpuGpuState::SoftwareDeferred, ready, NeedsGpu::LayerMask, || Some(false),
        );
        if cfg!(target_os = "windows") {
            assert_eq!(cached.policy.paint, NeedsGpuPaint::PaintDegraded);
            assert_eq!(cached.policy.escalation, NeedsGpuEscalation::StayOnCpu);
        }
        assert_eq!(
            resolve_win32_needs_gpu_escalation(
                Some((NeedsGpu::LayerMask, cached)),
                CpuFirst::Auto, Policy::Automatic, CpuGpuState::SoftwareDeferred, ready, NeedsGpu::OutlineGlyph,
            ),
            NeedsGpuEscalation::EscalateAllowSoftware,
            "Auto ready={ready}",
        );
        // Under CpuFirst::Only + Automatic, re-evaluating OutlineGlyph stays GpuUnavailable (never escalates).
        let only_cached = win32_needs_gpu_decision(
            CpuFirst::Only, Policy::Automatic, CpuGpuState::Waiting, ready, NeedsGpu::LayerMask, || Some(false),
        );
        assert_eq!(only_cached.policy.paint, NeedsGpuPaint::PaintDegraded);
        assert_eq!(
            resolve_win32_needs_gpu_escalation(
                Some((NeedsGpu::LayerMask, only_cached)),
                CpuFirst::Only, Policy::Automatic, CpuGpuState::Waiting, ready, NeedsGpu::OutlineGlyph,
            ),
            NeedsGpuEscalation::GpuUnavailable,
            "Only ready={ready}",
        );
    }
}
