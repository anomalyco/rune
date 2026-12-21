use super::{CpuFirst, WebStart};

#[test]
fn cpu_first_defaults_to_auto() {
    assert_eq!(CpuFirst::default(), CpuFirst::Auto);
}

#[test]
fn parse_env_recognizes_supported_values_and_rejects_unknowns() {
    assert_eq!(CpuFirst::parse_env("0"), Some(CpuFirst::Off));
    assert_eq!(CpuFirst::parse_env("off"), Some(CpuFirst::Off));
    assert_eq!(CpuFirst::parse_env("OFF"), Some(CpuFirst::Off));
    assert_eq!(CpuFirst::parse_env(" off "), Some(CpuFirst::Off));
    assert_eq!(CpuFirst::parse_env("only"), Some(CpuFirst::Only));
    assert_eq!(CpuFirst::parse_env("ONLY"), Some(CpuFirst::Only));
    assert_eq!(CpuFirst::parse_env("auto"), Some(CpuFirst::Auto));
    assert_eq!(CpuFirst::parse_env("AUTO"), Some(CpuFirst::Auto));
    assert_eq!(CpuFirst::parse_env("gpu"), Some(CpuFirst::Gpu));
    assert_eq!(CpuFirst::parse_env(" GPU "), Some(CpuFirst::Gpu));
    assert_eq!(CpuFirst::parse_env("prefer-gpu"), Some(CpuFirst::Gpu));
    assert_eq!(CpuFirst::parse_env("PREFER-GPU"), Some(CpuFirst::Gpu));
    assert_eq!(CpuFirst::parse_env(""), None);
    assert_eq!(CpuFirst::parse_env("   "), None);
    assert_eq!(CpuFirst::parse_env("1"), None);
    assert_eq!(CpuFirst::parse_env("bogus"), None);
}

#[test]
fn env_override_takes_precedence_over_builder_mode() {
    for configured in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        assert_eq!(configured.resolve(None), configured);
        assert_eq!(configured.resolve(Some("")), configured);
        assert_eq!(configured.resolve(Some("unknown")), configured);
        assert_eq!(configured.resolve(Some("0")), CpuFirst::Off);
        assert_eq!(configured.resolve(Some("off")), CpuFirst::Off);
        assert_eq!(configured.resolve(Some("only")), CpuFirst::Only);
        assert_eq!(configured.resolve(Some("auto")), CpuFirst::Auto);
        assert_eq!(configured.resolve(Some("gpu")), CpuFirst::Gpu);
        assert_eq!(configured.resolve(Some("prefer-gpu")), CpuFirst::Gpu);
    }
}

#[test]
fn desktop_opens_on_cpu_decision_matrix() {
    // Transparent windows or windows that already hold a GPU never open on CPU.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        for live_pool_gpu in [false, true] {
            assert!(!mode.opens_on_cpu(true, false, live_pool_gpu), "{mode:?} transparent");
            assert!(!mode.opens_on_cpu(false, true, live_pool_gpu), "{mode:?} has_gpu");
            assert!(!mode.opens_on_cpu(true, true, live_pool_gpu), "{mode:?} both");
        }
    }

    // Opaque window with no own GPU:
    // Auto and Gpu open on CPU first when no other window holds a live GPU.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu] {
        assert!(mode.opens_on_cpu(false, false, false), "{mode:?} no pool");
        assert!(!mode.opens_on_cpu(false, false, true), "{mode:?} live pool");
    }

    // Only opens on CPU even if another window already holds a live GPU.
    assert!(CpuFirst::Only.opens_on_cpu(false, false, false));
    assert!(CpuFirst::Only.opens_on_cpu(false, false, true));

    // Off never opens on CPU.
    assert!(!CpuFirst::Off.opens_on_cpu(false, false, false));
    assert!(!CpuFirst::Off.opens_on_cpu(false, false, true));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn painter_threads_is_bounded_between_one_and_twelve() {
    let threads = super::painter_threads();
    assert!((1..=12).contains(&threads), "expected 1..=12 painter threads, got {threads}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn desktop_opens_on_cpu_with_pool_ignores_software_pool_under_auto_automatic() {
    use crate::gpu::fallback::Policy;
    use rune_gpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, VirtualGpu};

    // Opaque second window with a software GPU in gpu_pool stays on CPU under Auto/Gpu + Automatic.
    assert!(CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, None));
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(Cpu)));
    // Pinned adapter reuses pooled software GPU.
    assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(Cpu)));
    assert!(!CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(Cpu)));
    // Hardware pool GPUs are always reused under Auto and Gpu.
    for hw in [IntegratedGpu, DiscreteGpu, VirtualGpu] {
        assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(hw)), "{hw:?}");
        assert!(!CpuFirst::Auto.opens_on_cpu_with_pool(Policy::Pinned, false, false, Some(hw)), "{hw:?} pinned");
        assert!(!CpuFirst::Gpu.opens_on_cpu_with_pool(Policy::Automatic, false, false, Some(hw)), "Gpu {hw:?}");
    }
    // Transparent windows or windows that already hold a GPU never open on CPU.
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
fn desktop_gpu_owed_decision_matrix() {
    // Not ready or retry backoff still active: never owed in any mode.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        assert!(!mode.gpu_owed(false), "{mode:?} not due");
    }

    // Ready and due: Auto/Gpu/Off allow background handover; Only suppresses it.
    assert!(CpuFirst::Auto.gpu_owed(true));
    assert!(CpuFirst::Gpu.gpu_owed(true));
    assert!(!CpuFirst::Only.gpu_owed(true));
    assert!(CpuFirst::Off.gpu_owed(true));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn linux_transparent_gpu_fallback_decision_matrix() {
    use crate::gpu::fallback::{Failure, Policy};
    use crate::render::cpu_boot::NeedsGpu;

    let pre_swapchain = [Failure::SurfaceCreate, Failure::DeviceCreate, Failure::SurfaceUnsupported];
    let post_or_transient = [
        Failure::SurfaceRefused,
        Failure::ShaderRejected,
        Failure::OutOfMemory,
        Failure::DeviceLost,
        Failure::RepeatedDeviceLost,
    ];

    // Transparent windows never open on CPU before trying the GPU (hardware, software, or none):
    // machines that can create a GPU surface stay 100% untouched for first window, second window,
    // and WindowOptions::overlay alike.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        for live_pool_gpu in [false, true] {
            assert!(!mode.opens_on_cpu(true, false, live_pool_gpu));
            assert!(!mode.opens_on_cpu(true, true, live_pool_gpu));
        }
    }

    // After pre-swapchain GPU startup fails on Linux:
    // Auto, Gpu, and Only with Automatic policy fall back to CpuPainter for visible transparent
    // windows instead of crashing startup when no GPU device can be created at all.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only] {
        for failure in pre_swapchain {
            assert!(mode.transparent_gpu_fallback(true, true, Policy::Automatic, failure), "{mode:?} {failure:?}");
            // Opaque or hidden windows never take this branch.
            assert!(!mode.transparent_gpu_fallback(true, false, Policy::Automatic, failure));
            assert!(!mode.transparent_gpu_fallback(false, true, Policy::Automatic, failure));
            // Pinned adapter (WGPU_ADAPTER_NAME) never silently falls back to CPU.
            assert!(!mode.transparent_gpu_fallback(true, true, Policy::Pinned, failure));
        }
        // Post-swapchain or transient errors never fall back to CPU (protects Wayland explicit sync).
        for failure in post_or_transient {
            assert!(!mode.transparent_gpu_fallback(true, true, Policy::Automatic, failure), "{mode:?} {failure:?}");
        }
    }

    // CpuFirst::Off explicitly requests GPU-only startup: never falls back to CPU.
    for policy in [Policy::Automatic, Policy::Pinned] {
        for failure in pre_swapchain.into_iter().chain(post_or_transient) {
            assert!(!CpuFirst::Off.transparent_gpu_fallback(true, true, policy, failure), "Off {policy:?} {failure:?}");
        }
    }

    // Once GPU startup has permanently failed (e.g. Linux transparent fallback with no Vulkan):
    // - Cosmetic modifiers paint degraded cleanly with StayOnCpu.
    // - Visibly-degradable hard blockers still paint degraded (preserving transparent fallback UI)
    //   but surface GpuUnavailable so diagnostics are never silently swallowed.
    // - NativeSurface never silently paints blank forever: frame 1 returns Unavailable (so Linux
    //   gives up the surface) and mid-session holds KeepPreviousFrame, both with GpuUnavailable.
    // - Non-degradable hard blockers return Unavailable on frame 1 and KeepPreviousFrame mid-session,
    //   both with GpuUnavailable.
    for reason in [
        NeedsGpu::LayerBlur,
        NeedsGpu::LayerMotionBlur,
        NeedsGpu::ScrollFadeBlur,
        NeedsGpu::LayerDropShadow,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
    ] {
        for first_frame_ready in [false, true] {
            let p = CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, super::CpuGpuState::Failed, first_frame_ready, reason);
            assert_eq!(p.paint, super::NeedsGpuPaint::PaintDegraded, "{reason:?} ready={first_frame_ready}");
            assert_eq!(p.escalation, super::NeedsGpuEscalation::StayOnCpu, "{reason:?} ready={first_frame_ready}");
        }
    }
    for reason in [NeedsGpu::ElementShader, NeedsGpu::LayerMask, NeedsGpu::Effect, NeedsGpu::LinearBlend] {
        for first_frame_ready in [false, true] {
            let p = CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, super::CpuGpuState::Failed, first_frame_ready, reason);
            assert_eq!(p.paint, super::NeedsGpuPaint::PaintDegraded, "{reason:?} ready={first_frame_ready}");
            assert_eq!(p.escalation, super::NeedsGpuEscalation::GpuUnavailable, "{reason:?} ready={first_frame_ready}");
        }
    }
    for reason in [
        NeedsGpu::NativeSurface,
        NeedsGpu::SlugText,
        NeedsGpu::OutlineGlyph,
        NeedsGpu::UnknownKind,
        NeedsGpu::Target,
    ] {
        let f1 = CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, super::CpuGpuState::Failed, false, reason);
        assert_eq!(f1.paint, super::NeedsGpuPaint::Unavailable, "{reason:?}");
        assert_eq!(f1.escalation, super::NeedsGpuEscalation::GpuUnavailable, "{reason:?}");
        let mid = CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, super::CpuGpuState::Failed, true, reason);
        assert_eq!(mid.paint, super::NeedsGpuPaint::KeepPreviousFrame, "{reason:?}");
        assert_eq!(mid.escalation, super::NeedsGpuEscalation::GpuUnavailable, "{reason:?}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_surface_after_gpu_failure_refuses_silent_blank_degraded_paint() {
    use super::{CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint, NeedsGpuPolicy};
    use crate::gpu::fallback::Policy;
    use crate::render::cpu_boot::NeedsGpu;

    for mode in [CpuFirst::Auto, CpuFirst::Only, CpuFirst::Off] {
        for policy in [Policy::Automatic, Policy::Pinned] {
            // Frame 1: must NOT paint a blank degraded frame or silently StayOnCpu.
            assert_eq!(
                mode.needs_gpu_policy(policy, CpuGpuState::Failed, false, NeedsGpu::NativeSurface),
                NeedsGpuPolicy {
                    paint: NeedsGpuPaint::Unavailable,
                    escalation: NeedsGpuEscalation::GpuUnavailable,
                },
                "{mode:?} {policy:?} frame 1",
            );
            // Mid-session: must keep the previous frame and report GpuUnavailable, never blank forever.
            assert_eq!(
                mode.needs_gpu_policy(policy, CpuGpuState::Failed, true, NeedsGpu::NativeSurface),
                NeedsGpuPolicy {
                    paint: NeedsGpuPaint::KeepPreviousFrame,
                    escalation: NeedsGpuEscalation::GpuUnavailable,
                },
                "{mode:?} {policy:?} mid-session",
            );
        }
    }

    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::NativeSurface, Some("player/video"), true, false),
        "rune: the first frame needs the GPU (NativeSurface, element \"player/video\"); no GPU handover is available on this CPU-only window",
    );
    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::NativeSurface, Some("player/video"), false, false),
        "rune: a frame needs the GPU (NativeSurface, element \"player/video\"); holding the previous CPU frame (no GPU handover)",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_unavailable_log_gate_is_not_suppressed_by_earlier_fallback_log() {
    use super::{NeedsGpuEscalation, NeedsGpuLogGate};

    // An earlier handover/fallback log on the window must NOT suppress a later GpuUnavailable log.
    let mut gate = NeedsGpuLogGate::default();
    assert!(gate.take(NeedsGpuEscalation::EscalateAllowSoftware));
    assert!(!gate.take(NeedsGpuEscalation::EscalateAllowSoftware));
    assert!(!gate.take(NeedsGpuEscalation::ProbeHardwareOnly));
    assert!(
        gate.take(NeedsGpuEscalation::GpuUnavailable),
        "earlier fallback log must not suppress GpuUnavailable",
    );
    assert!(
        !gate.take(NeedsGpuEscalation::GpuUnavailable),
        "GpuUnavailable must still log at most once per window",
    );

    // Dedicated flags remain independent in the reverse order as well.
    let mut reverse = NeedsGpuLogGate::default();
    assert!(reverse.take(NeedsGpuEscalation::GpuUnavailable));
    assert!(!reverse.take(NeedsGpuEscalation::GpuUnavailable));
    assert!(reverse.take(NeedsGpuEscalation::EscalateAllowSoftware));
    assert!(!reverse.take(NeedsGpuEscalation::EscalateAllowSoftware));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn needs_gpu_policy_keeps_cosmetic_on_cpu_for_software_and_only_while_preserving_hard_and_hardware() {
    use super::{CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint, NeedsGpuPolicy};
    use crate::gpu::fallback::Policy;
    use crate::render::cpu_boot::NeedsGpu;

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
    let hard_non_degradable = [
        NeedsGpu::SlugText,
        NeedsGpu::OutlineGlyph,
        NeedsGpu::UnknownKind,
        NeedsGpu::Target,
    ];

    // 1. Confirmed software-only window (SoftwareDeferred) + cosmetic modifiers:
    // paint degraded on BOTH frame 1 and mid-session with ZERO escalation to WARP/lavapipe.
    for reason in cosmetic {
        for first_frame_ready in [false, true] {
            assert_eq!(
                CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, first_frame_ready, reason),
                NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu },
                "SoftwareDeferred {reason:?} ready={first_frame_ready}",
            );
        }
    }

    // 2. Explicit CpuFirst::Only + cosmetic modifiers (Waiting or Building, Automatic or Pinned):
    // paint degraded on BOTH frame 1 and mid-session with ZERO GPU escalation.
    for reason in cosmetic {
        for policy in [Policy::Automatic, Policy::Pinned] {
            for state in [CpuGpuState::Waiting, CpuGpuState::Building] {
                for first_frame_ready in [false, true] {
                    assert_eq!(
                        CpuFirst::Only.needs_gpu_policy(policy, state, first_frame_ready, reason),
                        NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu },
                        "Only {policy:?} {state:?} {reason:?} ready={first_frame_ready}",
                    );
                }
            }
        }
    }

    // 3. Hard degradable blockers: pending Auto (Waiting/Building) and NativeSurface escalate;
    // on Windows, Auto + SoftwareDeferred keeps degradable non-NativeSurface blockers on CPU to
    // avoid D3D12 WARP; Only + Automatic never escalates (Policy::Pinned still escalates).
    for reason in hard_degradable {
        let is_native = matches!(reason, NeedsGpu::NativeSurface);
        for (mode, state, policy) in [
            (CpuFirst::Auto, CpuGpuState::Waiting, Policy::Automatic),
            (CpuFirst::Auto, CpuGpuState::Building, Policy::Automatic),
            (CpuFirst::Only, CpuGpuState::Waiting, Policy::Pinned),
            (CpuFirst::Only, CpuGpuState::SoftwareDeferred, Policy::Pinned),
        ] {
            assert_eq!(mode.needs_gpu_policy(policy, state, false, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::WaitForGpu, escalation: NeedsGpuEscalation::EscalateAllowSoftware }, "{mode:?} {state:?} {policy:?} {reason:?} f1");
            assert_eq!(mode.needs_gpu_policy(policy, state, true, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::EscalateAllowSoftware }, "{mode:?} {state:?} {policy:?} {reason:?} mid");
        }
        if cfg!(target_os = "windows") && !is_native {
            for ready in [false, true] {
                assert_eq!(CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, ready, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu }, "win deferred {reason:?} {ready}");
            }
        } else {
            assert_eq!(CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, false, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::WaitForGpu, escalation: NeedsGpuEscalation::EscalateAllowSoftware }, "deferred {reason:?} f1");
            assert_eq!(CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, true, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::EscalateAllowSoftware }, "deferred {reason:?} mid");
        }
        for state in [CpuGpuState::Waiting, CpuGpuState::Building, CpuGpuState::SoftwareDeferred] {
            let (f1, mid) = if is_native { (NeedsGpuPaint::Unavailable, NeedsGpuPaint::KeepPreviousFrame) } else { (NeedsGpuPaint::PaintDegraded, NeedsGpuPaint::PaintDegraded) };
            assert_eq!(CpuFirst::Only.needs_gpu_policy(Policy::Automatic, state, false, reason), NeedsGpuPolicy { paint: f1, escalation: NeedsGpuEscalation::GpuUnavailable }, "only {state:?} {reason:?} f1");
            assert_eq!(CpuFirst::Only.needs_gpu_policy(Policy::Automatic, state, true, reason), NeedsGpuPolicy { paint: mid, escalation: NeedsGpuEscalation::GpuUnavailable }, "only {state:?} {reason:?} mid");
        }
    }

    // 4. Hard non-degradable blockers escalate under Auto (and Only + Pinned), never Only + Automatic.
    for reason in hard_non_degradable {
        for (mode, state, policy) in [
            (CpuFirst::Auto, CpuGpuState::SoftwareDeferred, Policy::Automatic),
            (CpuFirst::Auto, CpuGpuState::Waiting, Policy::Automatic),
            (CpuFirst::Only, CpuGpuState::Waiting, Policy::Pinned),
        ] {
            assert_eq!(mode.needs_gpu_policy(policy, state, false, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::WaitForGpu, escalation: NeedsGpuEscalation::EscalateAllowSoftware });
            assert_eq!(mode.needs_gpu_policy(policy, state, true, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::KeepPreviousFrame, escalation: NeedsGpuEscalation::EscalateAllowSoftware });
        }
        for state in [CpuGpuState::Waiting, CpuGpuState::Building, CpuGpuState::SoftwareDeferred] {
            assert_eq!(CpuFirst::Only.needs_gpu_policy(Policy::Automatic, state, false, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::Unavailable, escalation: NeedsGpuEscalation::GpuUnavailable });
            assert_eq!(CpuFirst::Only.needs_gpu_policy(Policy::Automatic, state, true, reason), NeedsGpuPolicy { paint: NeedsGpuPaint::KeepPreviousFrame, escalation: NeedsGpuEscalation::GpuUnavailable });
        }
    }

    // 5. Pending hardware probe (Auto + Automatic, Waiting or Building) on cosmetic modifiers:
    // probes hardware only (never overrides software deferral, but hardware GPUs still promote).
    for reason in cosmetic {
        for state in [CpuGpuState::Waiting, CpuGpuState::Building] {
            assert_eq!(
                CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, state, false, reason),
                NeedsGpuPolicy { paint: NeedsGpuPaint::WaitForGpu, escalation: NeedsGpuEscalation::ProbeHardwareOnly },
                "pending probe frame 1 {state:?} {reason:?}",
            );
            assert_eq!(
                CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, state, true, reason),
                NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::ProbeHardwareOnly },
                "pending probe mid-session {state:?} {reason:?}",
            );
        }
    }

    // 6. CpuFirst::Gpu + Policy::Automatic probes hardware only for cosmetic modifiers (staying off
    // software WARP/lavapipe), while Policy::Pinned, CpuFirst::Off, and hard NeedsGpu escalate.
    for reason in cosmetic {
        assert_eq!(
            CpuFirst::Auto.needs_gpu_policy(Policy::Pinned, CpuGpuState::Waiting, false, reason).escalation,
            NeedsGpuEscalation::EscalateAllowSoftware,
        );
        assert_eq!(
            CpuFirst::Gpu.needs_gpu_policy(Policy::Pinned, CpuGpuState::Waiting, false, reason).escalation,
            NeedsGpuEscalation::EscalateAllowSoftware,
        );
        assert_eq!(
            CpuFirst::Gpu.needs_gpu_policy(Policy::Automatic, CpuGpuState::Waiting, false, reason).escalation,
            NeedsGpuEscalation::ProbeHardwareOnly,
        );
        assert_eq!(
            CpuFirst::Gpu.needs_gpu_policy(Policy::Automatic, CpuGpuState::SoftwareDeferred, true, reason),
            NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu },
        );
        assert_eq!(
            CpuFirst::Gpu.needs_gpu_policy(Policy::Automatic, CpuGpuState::Failed, true, reason),
            NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu },
        );
        assert_eq!(
            CpuFirst::Off.needs_gpu_policy(Policy::Automatic, CpuGpuState::Waiting, false, reason).escalation,
            NeedsGpuEscalation::EscalateAllowSoftware,
        );
    }
    for reason in hard_degradable.into_iter().chain(hard_non_degradable) {
        for (mode, policy) in [
            (CpuFirst::Gpu, Policy::Automatic),
            (CpuFirst::Off, Policy::Automatic),
            (CpuFirst::Auto, Policy::Pinned),
        ] {
            assert_eq!(mode.needs_gpu_policy(policy, CpuGpuState::SoftwareDeferred, true, reason).escalation, NeedsGpuEscalation::EscalateAllowSoftware, "{mode:?} {policy:?} hard blocker {reason:?} must escalate from SoftwareDeferred");
        }
    }

    // 7. HandingOver keeps previous CPU frame (never flashes degraded right before DComp commit).
    for reason in cosmetic.into_iter().chain(hard_degradable).chain(hard_non_degradable) {
        assert_eq!(
            CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::HandingOver, false, reason),
            NeedsGpuPolicy { paint: NeedsGpuPaint::WaitForGpu, escalation: NeedsGpuEscalation::StayOnCpu },
        );
        assert_eq!(
            CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::HandingOver, true, reason),
            NeedsGpuPolicy { paint: NeedsGpuPaint::KeepPreviousFrame, escalation: NeedsGpuEscalation::StayOnCpu },
        );
    }
}

#[test]
fn web_start_decision_matrix() {
    // Document pages always start on the GPU regardless of CpuFirst.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        assert_eq!(mode.web_start(true, false), WebStart::GpuFirst, "{mode:?} document");
        assert_eq!(mode.web_start(true, true), WebStart::GpuFirst, "{mode:?} document+embedded");
    }

    // Inline embedded canvases and islands honor CpuFirst::Only; Auto/Gpu/Off start on the GPU.
    assert_eq!(CpuFirst::Auto.web_start(false, true), WebStart::GpuFirst);
    assert_eq!(CpuFirst::Gpu.web_start(false, true), WebStart::GpuFirst);
    assert_eq!(CpuFirst::Only.web_start(false, true), WebStart::CpuOnly);
    assert_eq!(CpuFirst::Off.web_start(false, true), WebStart::GpuFirst);

    // Full-window pages follow the resolved CpuFirst mode.
    assert_eq!(CpuFirst::Auto.web_start(false, false), WebStart::CpuFirst);
    assert_eq!(CpuFirst::Gpu.web_start(false, false), WebStart::CpuFirstGpu);
    assert_eq!(CpuFirst::Only.web_start(false, false), WebStart::CpuOnly);
    assert_eq!(CpuFirst::Off.web_start(false, false), WebStart::GpuFirst);
    assert!(WebStart::CpuFirst.is_cpu_first() && WebStart::CpuFirstGpu.is_cpu_first());
    assert!(!WebStart::CpuOnly.is_cpu_first() && !WebStart::GpuFirst.is_cpu_first());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn macos_opens_on_cpu_decision_matrix() {
    use crate::gpu::fallback::Policy;
    use crate::render::cpu_boot::NeedsGpu;

    // Already holding a GPU (or explicit initial_gpu) never opens on CPU.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only, CpuFirst::Off] {
        for policy in [Policy::Automatic, Policy::Pinned] {
            for has_metal in [false, true] {
                assert!(!mode.macos_opens_on_cpu(policy, true, has_metal), "{mode:?} {policy:?} metal={has_metal}");
            }
        }
    }

    // Macs with a Metal device keep their GPU path unchanged under Auto and Gpu;
    // without Metal under Policy::Automatic both fall back gracefully to CPU.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu] {
        assert!(!mode.macos_opens_on_cpu(Policy::Automatic, false, true));
        assert!(!mode.macos_opens_on_cpu(Policy::Pinned, false, true));
        assert!(mode.macos_opens_on_cpu(Policy::Automatic, false, false));
        assert!(!mode.macos_opens_on_cpu(Policy::Pinned, false, false));
    }

    // CpuFirst::Only / RUNE_CPU_FIRST=only always opens on CPU when no GPU is held.
    for policy in [Policy::Automatic, Policy::Pinned] {
        for has_metal in [false, true] {
            assert!(CpuFirst::Only.macos_opens_on_cpu(policy, false, has_metal), "Only {policy:?} metal={has_metal}");
        }
    }

    // CpuFirst::Off explicitly opts out of CPU rendering even without Metal.
    for policy in [Policy::Automatic, Policy::Pinned] {
        for has_metal in [false, true] {
            assert!(!CpuFirst::Off.macos_opens_on_cpu(policy, false, has_metal), "Off {policy:?} metal={has_metal}");
        }
    }
    // Lazy probe runs only for Auto/Gpu + Automatic without a GPU, and falls back when Metal lacks MTLSharedEvent.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu] {
        assert!(mode.macos_opens_on_cpu_lazy(Policy::Automatic, false, || false));
        assert!(!mode.macos_opens_on_cpu_lazy(Policy::Pinned, false, || panic!("pinned must skip probe")));
        assert!(!mode.macos_opens_on_cpu_lazy(Policy::Automatic, true, || panic!("has_gpu must skip probe")));
    }
    assert!(CpuFirst::Only.macos_opens_on_cpu_lazy(Policy::Automatic, false, || panic!("Only must skip probe")));
    assert!(!CpuFirst::Off.macos_opens_on_cpu_lazy(Policy::Automatic, false, || panic!("Off must skip probe")));

    // Degradable NeedsGpu reasons paint degraded on macOS CPU windows; non-degradable do not.
    for reason in [
        NeedsGpu::LayerBlur,
        NeedsGpu::ElementShader,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
        NeedsGpu::Effect,
        NeedsGpu::NativeSurface,
        NeedsGpu::LinearBlend,
    ] {
        assert!(CpuFirst::macos_degraded_paint(reason), "{reason:?}");
    }
    for reason in [NeedsGpu::SlugText, NeedsGpu::OutlineGlyph, NeedsGpu::UnknownKind, NeedsGpu::Target] {
        assert!(!CpuFirst::macos_degraded_paint(reason), "{reason:?}");
    }
}

#[test]
fn needs_gpu_names_cover_all_variants() {
    use crate::render::cpu_boot::NeedsGpu;

    let cases = [
        (NeedsGpu::LinearBlend, "LinearBlend"),
        (NeedsGpu::NativeSurface, "NativeSurface"),
        (NeedsGpu::SlugText, "SlugText"),
        (NeedsGpu::LayerBlur, "LayerBlur"),
        (NeedsGpu::ElementShader, "ElementShader"),
        (NeedsGpu::LayerMask, "LayerMask"),
        (NeedsGpu::LayerMotionBlur, "LayerMotionBlur"),
        (NeedsGpu::ScrollFadeBlur, "ScrollFadeBlur"),
        (NeedsGpu::LayerDropShadow, "LayerDropShadow"),
        (NeedsGpu::TurnedLayer, "TurnedLayer"),
        (NeedsGpu::BackdropBlur, "BackdropBlur"),
        (NeedsGpu::Effect, "Effect"),
        (NeedsGpu::OutlineGlyph, "OutlineGlyph"),
        (NeedsGpu::UnknownKind, "UnknownKind"),
        (NeedsGpu::Target, "Target"),
    ];
    for (reason, expected) in cases {
        assert_eq!(reason.name(), expected);
    }
}

#[test]
fn needs_gpu_log_env_gate_matches_gpu_log_and_perf_warn() {
    use std::ffi::OsStr;

    let os = OsStr::new;
    assert!(!super::needs_gpu_log_enabled_for(None, None));
    assert!(!super::needs_gpu_log_enabled_for(Some(os("")), Some(os(""))));
    assert!(!super::needs_gpu_log_enabled_for(Some(os("0")), Some(os("0"))));
    assert!(!super::needs_gpu_log_enabled_for(Some(os("0")), None));
    assert!(!super::needs_gpu_log_enabled_for(None, Some(os("0"))));
    assert!(super::needs_gpu_log_enabled_for(Some(os("1")), None));
    assert!(super::needs_gpu_log_enabled_for(None, Some(os("1"))));
    assert!(super::needs_gpu_log_enabled_for(Some(os("0")), Some(os("1"))));
    assert!(super::needs_gpu_log_enabled_for(Some(os("1")), Some(os("0"))));
    assert!(super::needs_gpu_log_enabled_for(Some(os("true")), None));
}

#[test]
fn format_needs_gpu_log_includes_reason_and_optional_element() {
    use crate::render::cpu_boot::NeedsGpu;

    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::ElementShader, Some("logout/head"), true, true),
        "rune: the first frame needs the GPU (ElementShader, element \"logout/head\"); it waits for the GPU instead of showing a CPU frame"
    );
    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::ElementShader, None, true, true),
        "rune: the first frame needs the GPU (ElementShader); it waits for the GPU instead of showing a CPU frame"
    );
    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::LayerBlur, Some(""), true, true),
        "rune: the first frame needs the GPU (LayerBlur); it waits for the GPU instead of showing a CPU frame"
    );
    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::LayerBlur, Some("modal/sheet"), false, true),
        "rune: a frame needs the GPU (LayerBlur, element \"modal/sheet\"); starting GPU handover"
    );
    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::SlugText, None, true, false),
        "rune: the first frame needs the GPU (SlugText); no GPU handover is available on this CPU-only window"
    );
    assert_eq!(
        super::format_needs_gpu_log(NeedsGpu::OutlineGlyph, Some("badge/glyph"), false, false),
        "rune: a frame needs the GPU (OutlineGlyph, element \"badge/glyph\"); holding the previous CPU frame (no GPU handover)"
    );
}

#[test]
fn record_needs_gpu_marks_preserves_mark_and_records_first_reason_and_element() {
    use crate::render::cpu_boot::NeedsGpu;

    {
        let _scope = crate::marks::test_scope();
        super::record_needs_gpu_marks(NeedsGpu::ElementShader, Some("logout/head"));
        // Subsequent events must not overwrite either the mark or the paired notes.
        super::record_needs_gpu_marks(NeedsGpu::LayerBlur, Some("other/node"));

        let marks = crate::marks::marks();
        let count = marks.iter().filter(|(name, _)| *name == "cpu_first.needs_gpu").count();
        assert_eq!(count, 1, "existing cpu_first.needs_gpu mark name must be recorded verbatim once");

        let notes = crate::marks::notes();
        assert!(notes.contains(&("cpu_first.needs_gpu", "ElementShader")), "notes: {notes:?}");
        assert!(notes.contains(&("cpu_first.needs_gpu.element", "logout/head")), "notes: {notes:?}");
    }

    // An unkeyed/scene-wide first event must not inherit a later event's element path.
    {
        let _scope = crate::marks::test_scope();
        super::record_needs_gpu_marks(NeedsGpu::LayerBlur, None);
        super::record_needs_gpu_marks(NeedsGpu::ElementShader, Some("card/fx"));

        let marks = crate::marks::marks();
        assert!(marks.iter().any(|(name, _)| *name == "cpu_first.needs_gpu"));

        let notes = crate::marks::notes();
        assert!(notes.contains(&("cpu_first.needs_gpu", "LayerBlur")), "notes: {notes:?}");
        assert!(
            !notes.iter().any(|(k, _)| *k == "cpu_first.needs_gpu.element"),
            "unkeyed first event must omit element note: {notes:?}"
        );
    }

    // Characters that break unescaped note consumers (quotes, backslashes, newlines) are sanitized.
    {
        let _scope = crate::marks::test_scope();
        super::record_needs_gpu_marks(NeedsGpu::BackdropBlur, Some("row\"a\\b\nc"));

        let notes = crate::marks::notes();
        assert!(notes.contains(&("cpu_first.needs_gpu", "BackdropBlur")), "notes: {notes:?}");
        assert!(notes.contains(&("cpu_first.needs_gpu.element", "row'a/b c")), "notes: {notes:?}");
    }
}

#[test]
fn scene_needs_gpu_cause_maps_keyed_and_unkeyed_elements() {
    use crate::render::cpu_boot::{NeedsGpu, Scene};
    use crate::{Color, ElementShader, Env, Runtime, el};

    const SHADER_WGSL: &str = "\
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
";

    // Keyed `El::shader` element (not a turned plain box).
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 120.0).child(
                el().key("logout").child(
                    el().key("head")
                        .size(32.0, 32.0)
                        .fill(Color::WHITE)
                        .shader(ElementShader::new(SHADER_WGSL)),
                ),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (120, 120), rt.clear_color());
    let (why, idx) = scene.needs_gpu_cause().expect("shader must require GPU");
    assert_eq!(why, NeedsGpu::ElementShader);
    assert!(idx.is_some());
    assert_eq!(rt.core().needs_gpu_element_label(why, idx).as_deref(), Some("logout/head"));

    // Keyed `El::blur` layer with a keyed child blames the layer owner, not its child.
    let mut rt_blur = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 120.0).child(
                el().key("card").child(
                    el().key("halo")
                        .size(48.0, 48.0)
                        .blur(6.0)
                        .child(el().key("inner").size(16.0, 16.0).fill(Color::WHITE)),
                ),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_blur.frame(0.0);
    let scene_blur = Scene::new(
        &rt_blur.instances,
        &rt_blur.text.atlas,
        &rt_blur.images,
        (120, 120),
        rt_blur.clear_color(),
    );
    let (why, idx) = scene_blur.needs_gpu_cause().expect("blur must require GPU");
    assert_eq!(why, NeedsGpu::LayerBlur);
    assert_eq!(rt_blur.core().needs_gpu_element_label(why, idx).as_deref(), Some("card/halo"));

    // Nested `El::backdrop_blur` inside an enclosing opacity layer.
    let mut rt_bg = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 120.0).child(
                el().key("panel")
                    .size(120.0, 120.0)
                    .opacity(0.5)
                    .child(el().size(16.0, 16.0).fill(Color::WHITE))
                    .child(el().key("glass").size(32.0, 32.0).backdrop_blur(8.0)),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_bg.frame(0.0);
    let scene_bg = Scene::new(
        &rt_bg.instances,
        &rt_bg.text.atlas,
        &rt_bg.images,
        (120, 120),
        rt_bg.clear_color(),
    );
    let (why, idx) = scene_bg.needs_gpu_cause().expect("nested backdrop blur must require GPU");
    assert_eq!(why, NeedsGpu::BackdropBlur);
    assert_eq!(rt_bg.core().needs_gpu_element_label(why, idx).as_deref(), Some("panel/glass"));

    // Unkeyed leaf inside a keyed ancestor reports the ancestor scope.
    let mut rt_anc = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 120.0)
                .child(el().key("toolbar").child(el().size(32.0, 32.0).fill(Color::WHITE).blur(6.0)))
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_anc.frame(0.0);
    let scene_anc = Scene::new(
        &rt_anc.instances,
        &rt_anc.text.atlas,
        &rt_anc.images,
        (120, 120),
        rt_anc.clear_color(),
    );
    let (why, idx) = scene_anc.needs_gpu_cause().expect("blur must require GPU");
    assert_eq!(why, NeedsGpu::LayerBlur);
    assert_eq!(rt_anc.core().needs_gpu_element_label(why, idx).as_deref(), Some("toolbar"));

    // Completely unkeyed element yields `None` cleanly.
    let mut rt_unkeyed = Runtime::new(
        (),
        |_, _| el().size(120.0, 120.0).child(el().size(32.0, 32.0).fill(Color::WHITE).blur(6.0)),
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_unkeyed.frame(0.0);
    let scene_unkeyed = Scene::new(
        &rt_unkeyed.instances,
        &rt_unkeyed.text.atlas,
        &rt_unkeyed.images,
        (120, 120),
        rt_unkeyed.clear_color(),
    );
    let (why, idx) = scene_unkeyed.needs_gpu_cause().expect("blur must require GPU");
    assert_eq!(why, NeedsGpu::LayerBlur);
    assert_eq!(rt_unkeyed.core().needs_gpu_element_label(why, idx), None);

    // Scene-wide `LinearBlend` yields `None` instance index and `None` element label.
    let scene_linear = scene_unkeyed.srgb_blend(false);
    assert_eq!(scene_linear.needs_gpu_cause(), Some((NeedsGpu::LinearBlend, None)));
    assert_eq!(rt_unkeyed.core().needs_gpu_element_label(NeedsGpu::LinearBlend, None), None);
}

#[test]
fn needs_gpu_diagnostics_preserve_core_type_sizes() {
    assert_eq!(std::mem::size_of::<crate::render::Instance>(), 128);
    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn initial_cpu_render_tier_distinguishes_pending_auto_from_settled_cpu() {
    use crate::RenderTier;
    use super::frame_host::initial_cpu_render_tier;

    // Windows / Linux CpuFirst::Auto and CpuFirst::Gpu start pending (`None`) while awaiting GPU handover.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Auto, false, true), None);
    assert_eq!(initial_cpu_render_tier(CpuFirst::Gpu, false, true), None);
    // CpuFirst::Only settles immediately on SoftwareCpu.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Only, false, true), Some(RenderTier::SoftwareCpu));
    // Permanent GPU failure (`GpuJob::Failed`) settles immediately on SoftwareCpu.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Auto, true, true), Some(RenderTier::SoftwareCpu));
    assert_eq!(initial_cpu_render_tier(CpuFirst::Gpu, true, true), Some(RenderTier::SoftwareCpu));
    // macOS CPU-open (no Metal or CpuFirst::Only; no handover path) settles immediately on SoftwareCpu.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Auto, false, false), Some(RenderTier::SoftwareCpu));
    assert_eq!(initial_cpu_render_tier(CpuFirst::Gpu, false, false), Some(RenderTier::SoftwareCpu));
}

#[test]
fn linux_can_open_on_cpu_allows_hidden_x11_and_blocks_hidden_wayland() {
    assert!(CpuFirst::linux_can_open_on_cpu(true, true));
    assert!(!CpuFirst::linux_can_open_on_cpu(false, true));
    assert!(CpuFirst::linux_can_open_on_cpu(true, false));
    assert!(CpuFirst::linux_can_open_on_cpu(false, false));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn linux_hidden_x11_transparent_gpu_fallback_decision_matrix() {
    use crate::gpu::fallback::{Failure, Policy};

    let pre_swapchain = [Failure::SurfaceCreate, Failure::DeviceCreate, Failure::SurfaceUnsupported];
    let hidden_x11 = CpuFirst::linux_can_open_on_cpu(false, false);
    let hidden_wayland = CpuFirst::linux_can_open_on_cpu(false, true);
    assert!(hidden_x11);
    assert!(!hidden_wayland);

    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only] {
        for failure in pre_swapchain {
            // Hidden X11 transparent windows fall back to CpuPainter on pre-swapchain GPU failure.
            assert!(mode.transparent_gpu_fallback(hidden_x11, true, Policy::Automatic, failure));
            // Hidden Wayland windows never take the CPU fallback branch.
            assert!(!mode.transparent_gpu_fallback(hidden_wayland, true, Policy::Automatic, failure));
            // Opaque hidden X11 windows open directly on CPU rather than via transparent fallback.
            assert!(!mode.transparent_gpu_fallback(hidden_x11, false, Policy::Automatic, failure));
            // Pinned adapters never fall back to CPU.
            assert!(!mode.transparent_gpu_fallback(hidden_x11, true, Policy::Pinned, failure));
        }
        assert!(!mode.transparent_gpu_fallback(hidden_x11, true, Policy::Automatic, Failure::SurfaceRefused));
    }
    for failure in pre_swapchain {
        assert!(!CpuFirst::Off.transparent_gpu_fallback(hidden_x11, true, Policy::Automatic, failure));
    }
}

#[test]
fn missing_cpu_boot_warning_only_fires_for_explicit_non_off_requests() {
    use super::format_missing_cpu_boot_warning;

    for (configured, env) in [
        (CpuFirst::Auto, None),
        (CpuFirst::Auto, Some("")),
        (CpuFirst::Auto, Some("unknown")),
        (CpuFirst::Off, None),
        (CpuFirst::Auto, Some("0")),
        (CpuFirst::Only, Some("off")),
        (CpuFirst::Gpu, Some(" OFF ")),
    ] {
        assert_eq!(
            format_missing_cpu_boot_warning(configured, "RUNE_CPU_FIRST", env),
            None,
            "expected silence for ({configured:?}, {env:?})",
        );
    }

    for (configured, env_name, env, needle) in [
        (CpuFirst::Only, "RUNE_CPU_FIRST", None, "CpuFirst::Only"),
        (CpuFirst::Gpu, "RUNE_CPU_FIRST", None, "CpuFirst::Gpu"),
        (CpuFirst::Only, "RUNE_CPU_FIRST", Some("unknown"), "CpuFirst::Only"),
        (CpuFirst::Auto, "RUNE_CPU_FIRST", Some("only"), "RUNE_CPU_FIRST=only"),
        (CpuFirst::Off, "RUNE_CPU_FIRST", Some(" auto "), "RUNE_CPU_FIRST=auto"),
        (
            CpuFirst::Auto,
            "globalThis.RUNE_CPU_FIRST",
            Some("prefer-gpu"),
            "globalThis.RUNE_CPU_FIRST=prefer-gpu",
        ),
    ] {
        let msg = format_missing_cpu_boot_warning(configured, env_name, env)
            .expect("expected missing cpu-boot warning");
        assert!(msg.contains(needle), "expected {needle:?} in {msg:?}");
        assert!(msg.contains("cpu-boot"), "expected `cpu-boot` in {msg:?}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn warn_missing_cpu_boot_emits_diagnostic_and_mark_once() {
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    use super::{warn_missing_cpu_boot, warn_missing_cpu_boot_with};

    if cfg!(feature = "cpu-boot") {
        assert_eq!(
            warn_missing_cpu_boot(CpuFirst::Only, "RUNE_CPU_FIRST", Some("only")),
            None,
        );
    }

    let _marks = crate::marks::test_scope();
    let tid = std::thread::current().id();
    let diags = Arc::new(Mutex::new(Vec::<(rune_core::diagnostic::DiagnosticCode, String)>::new()));
    let sink = Arc::clone(&diags);
    let _tap = rune_core::diagnostic::tap_diagnostics(move |d| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push((d.code(), d.message().to_owned()));
        }
    });

    let warned = AtomicBool::new(false);
    // Silent combinations must neither warn nor arm the once-gate.
    assert_eq!(warn_missing_cpu_boot_with(&warned, CpuFirst::Auto, "RUNE_CPU_FIRST", None), None);
    assert_eq!(
        warn_missing_cpu_boot_with(&warned, CpuFirst::Only, "RUNE_CPU_FIRST", Some("off")),
        None,
    );
    assert!(diags.lock().unwrap().is_empty());

    let first = warn_missing_cpu_boot_with(&warned, CpuFirst::Only, "RUNE_CPU_FIRST", None)
        .expect("first explicit request must warn");
    assert!(first.contains("CpuFirst::Only") && first.contains("cpu-boot"));

    // Subsequent requests using the same once-gate stay silent.
    assert_eq!(
        warn_missing_cpu_boot_with(&warned, CpuFirst::Auto, "RUNE_CPU_FIRST", Some("only")),
        None,
    );

    let recorded = diags.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback);
    assert_eq!(recorded[0].1, first);
    assert_eq!(
        crate::marks::marks().iter().filter(|&&(k, _)| k == "cpu_first.feature_missing").count(),
        1,
    );
    assert!(crate::marks::notes().contains(&("cpu_first.feature_missing", "cpu-boot")));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn desktop_opens_on_cpu_with_pool_info_ignores_kepler_nvk_under_automatic() {
    use crate::gpu::fallback::Policy;
    use rune_gpu::{AdapterInfo, Backend, DeviceType, present_policy::NVIDIA_VENDOR_ID};

    let kepler_nvk = AdapterInfo { name: "NVIDIA GeForce GTX 650 (NVK GK107)".into(), vendor: NVIDIA_VENDOR_ID, device: 0x0FC6, driver: "Vulkan".into(), ..AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan) };
    let kepler_prop = AdapterInfo { name: "NVIDIA GeForce GTX 650".into(), vendor: NVIDIA_VENDOR_ID, device: 0x0FC6, driver: "NVIDIA".into(), ..AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan) };
    let intel = AdapterInfo { name: "Intel Iris Xe".into(), vendor: 0x8086, device: 0x9A49, ..AdapterInfo::new(DeviceType::IntegratedGpu, Backend::Vulkan) };

    assert!(CpuFirst::Auto.opens_on_cpu_with_pool_info(Policy::Automatic, false, false, Some(&kepler_nvk)));
    assert!(CpuFirst::Gpu.opens_on_cpu_with_pool_info(Policy::Automatic, false, false, Some(&kepler_nvk)));
    assert!(!CpuFirst::Auto.opens_on_cpu_with_pool_info(Policy::Pinned, false, false, Some(&kepler_nvk)));
    assert!(!CpuFirst::Off.opens_on_cpu_with_pool_info(Policy::Automatic, false, false, Some(&kepler_nvk)));
    assert!(!CpuFirst::Auto.opens_on_cpu_with_pool_info(Policy::Automatic, false, false, Some(&kepler_prop)));
    assert!(!CpuFirst::Auto.opens_on_cpu_with_pool_info(Policy::Automatic, false, false, Some(&intel)));
}
