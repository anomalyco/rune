//! Policy and simulation tests for Windows `CpuFirst::Gpu` direct WARP-HWND handover and
//! hardware-first plain-HWND fallback when DirectComposition initialization fails.

use super::{
    IdleHandover, idle_handover_action, should_defer_prepared_adapter,
    should_fallback_dcomp_failure_to_hwnd, should_prefer_warp_hwnd_handover,
    should_retry_warp_on_hwnd, should_start_warp_hwnd_directly,
};
use crate::{
    gpu::{
        fallback::Policy,
        pick::{WARP_DEVICE_ID, WARP_VENDOR_ID, has_hardware_dxgi_in},
    },
    window::CpuFirst,
};
use wgpu::{AdapterInfo, Backend, DeviceType, Dx12SwapchainKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimAdapterEnv {
    Hardware(DeviceType),
    SoftwareOnly,
    NonD3d12Fallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimSwapchain {
    DcompVisual,
    PlainHwnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimOutcome {
    HandedOver { device_type: DeviceType, swapchain: SimSwapchain },
    SoftwareDeferred,
    DcompFailed,
}

fn adapter_info_for(env: SimAdapterEnv) -> AdapterInfo {
    match env {
        SimAdapterEnv::Hardware(dt) => AdapterInfo {
            name: "NVIDIA GeForce RTX 4090".into(),
            vendor: 0x10DE,
            device: 0x2684,
            driver: "32.0.15.6636".into(),
            ..AdapterInfo::new(dt, Backend::Dx12)
        },
        SimAdapterEnv::SoftwareOnly | SimAdapterEnv::NonD3d12Fallback => AdapterInfo {
            name: "Microsoft Basic Render Driver".into(),
            vendor: WARP_VENDOR_ID,
            device: WARP_DEVICE_ID,
            driver: "10.0.19041.3636".into(),
            ..AdapterInfo::new(DeviceType::Cpu, Backend::Dx12)
        },
    }
}

/// Models `Host::cpu_idle` -> `thread::prepare` with DirectComposition availability and
/// hardware-first plain-HWND fallback (`Gpu::for_surface_setup_on`).
fn simulate_prepare_on_idle(
    env: SimAdapterEnv,
    mode: CpuFirst,
    policy: Policy,
    env_override: Option<Dx12SwapchainKind>,
    dcomp_available: bool,
) -> SimOutcome {
    let dxgi_list: &[(u32, u32, bool)] = match env {
        SimAdapterEnv::Hardware(_) => &[(0x10DE, 0x2C05, false), (WARP_VENDOR_ID, WARP_DEVICE_ID, true)],
        SimAdapterEnv::SoftwareOnly => &[(WARP_VENDOR_ID, WARP_DEVICE_ID, true)],
        SimAdapterEnv::NonD3d12Fallback => &[(0x1AB8, 0x4005, false), (WARP_VENDOR_ID, WARP_DEVICE_ID, true)],
    };
    let (defer_software, direct_warp_hwnd) = match idle_handover_action(
        mode,
        policy,
        true,
        || Some(has_hardware_dxgi_in(dxgi_list)),
    ) {
        IdleHandover::DeferSoftware => return SimOutcome::SoftwareDeferred,
        IdleHandover::Start { defer_software, direct_warp_hwnd } => (defer_software, direct_warp_hwnd),
        IdleHandover::Skip => unreachable!("CpuFirst::Auto/Gpu with ready_and_due=true never skips"),
    };

    let swapchain_kind = env_override.unwrap_or(Dx12SwapchainKind::DxgiFromVisual);
    let prefer_warp_hwnd = should_prefer_warp_hwnd_handover(policy, env_override);
    if should_start_warp_hwnd_directly(direct_warp_hwnd, swapchain_kind, policy, env_override) {
        return SimOutcome::HandedOver {
            device_type: DeviceType::Cpu,
            swapchain: SimSwapchain::PlainHwnd,
        };
    }

    let (has_dcomp_handover, swapchain) = match swapchain_kind {
        Dx12SwapchainKind::DxgiFromHwnd => (false, SimSwapchain::PlainHwnd),
        Dx12SwapchainKind::DxgiFromVisual if dcomp_available => (true, SimSwapchain::DcompVisual),
        Dx12SwapchainKind::DxgiFromVisual => {
            if should_fallback_dcomp_failure_to_hwnd(policy, env_override) {
                (false, SimSwapchain::PlainHwnd)
            } else {
                return SimOutcome::DcompFailed;
            }
        }
    };

    // Normal hardware-first setup (`for_surface_setup` or `for_surface_setup_on(hwnd_instance)`):
    // real hardware adapters succeed directly; `NonD3d12Fallback` fails hardware device creation
    // and falls through to WARP.
    let info = adapter_info_for(env);
    if should_defer_prepared_adapter(defer_software, info.device_type) {
        return SimOutcome::SoftwareDeferred;
    }
    if should_retry_warp_on_hwnd(has_dcomp_handover, prefer_warp_hwnd, &info) {
        return SimOutcome::HandedOver {
            device_type: DeviceType::Cpu,
            swapchain: SimSwapchain::PlainHwnd,
        };
    }
    SimOutcome::HandedOver { device_type: info.device_type, swapchain }
}

#[test]
fn cpu_first_gpu_warp_hwnd_direct_and_dcomp_failure_policy() {
    use Dx12SwapchainKind::{DxgiFromHwnd as Hwnd, DxgiFromVisual as Visual};

    let sw = idle_handover_action(CpuFirst::Gpu, Policy::Automatic, true, || Some(false));
    assert_eq!(sw, IdleHandover::Start { defer_software: false, direct_warp_hwnd: true });
    assert!(matches!(
        sw,
        IdleHandover::Start { direct_warp_hwnd, .. }
            if should_start_warp_hwnd_directly(direct_warp_hwnd, Visual, Policy::Automatic, None)
    ));

    let hw = idle_handover_action(CpuFirst::Gpu, Policy::Automatic, true, || Some(true));
    assert_eq!(hw, IdleHandover::Start { defer_software: false, direct_warp_hwnd: false });
    assert!(matches!(
        hw,
        IdleHandover::Start { direct_warp_hwnd, .. }
            if !should_start_warp_hwnd_directly(direct_warp_hwnd, Visual, Policy::Automatic, None)
    ));
    assert_eq!(idle_handover_action(CpuFirst::Gpu, Policy::Automatic, true, || None), hw);
    assert_eq!(idle_handover_action(CpuFirst::Gpu, Policy::Pinned, true, || Some(false)), hw);
    assert_eq!(
        idle_handover_action(CpuFirst::Auto, Policy::Automatic, true, || Some(false)),
        IdleHandover::DeferSoftware
    );
    assert_eq!(
        idle_handover_action(CpuFirst::Auto, Policy::Automatic, true, || Some(true)),
        IdleHandover::Start { defer_software: true, direct_warp_hwnd: false }
    );

    assert!(should_fallback_dcomp_failure_to_hwnd(Policy::Automatic, None));
    assert!(should_fallback_dcomp_failure_to_hwnd(Policy::Automatic, Some(Hwnd)));
    assert!(!should_fallback_dcomp_failure_to_hwnd(Policy::Automatic, Some(Visual)));
    assert!(!should_fallback_dcomp_failure_to_hwnd(Policy::Pinned, None));
    assert!(!should_fallback_dcomp_failure_to_hwnd(Policy::Pinned, Some(Hwnd)));
    assert!(!should_fallback_dcomp_failure_to_hwnd(Policy::Pinned, Some(Visual)));
}

#[test]
fn non_d3d12_fallback_dcomp_failure_under_cpu_first_gpu_and_auto() {
    // Legacy non-D3D12 virtual adapter reports hardware to DXGI, then falls through to WARP.
    // Under DirectComposition failure, CpuFirst::Gpu hands over to WARP over plain HWND, while
    // CpuFirst::Auto defers cleanly via `should_defer_prepared_adapter`.
    assert_eq!(
        simulate_prepare_on_idle(SimAdapterEnv::NonD3d12Fallback, CpuFirst::Gpu, Policy::Automatic, None, false),
        SimOutcome::HandedOver { device_type: DeviceType::Cpu, swapchain: SimSwapchain::PlainHwnd }
    );
    assert_eq!(
        simulate_prepare_on_idle(SimAdapterEnv::NonD3d12Fallback, CpuFirst::Auto, Policy::Automatic, None, false),
        SimOutcome::SoftwareDeferred
    );

    // Software-only host skips DirectComposition directly under CpuFirst::Gpu and defers under Auto.
    assert_eq!(
        simulate_prepare_on_idle(SimAdapterEnv::SoftwareOnly, CpuFirst::Gpu, Policy::Automatic, None, false),
        SimOutcome::HandedOver { device_type: DeviceType::Cpu, swapchain: SimSwapchain::PlainHwnd }
    );
    assert_eq!(
        simulate_prepare_on_idle(SimAdapterEnv::SoftwareOnly, CpuFirst::Auto, Policy::Automatic, None, false),
        SimOutcome::SoftwareDeferred
    );

    // With DirectComposition available, NonD3d12Fallback still retries WARP on plain HWND under
    // CpuFirst::Gpu and defers under CpuFirst::Auto.
    assert_eq!(
        simulate_prepare_on_idle(SimAdapterEnv::NonD3d12Fallback, CpuFirst::Gpu, Policy::Automatic, None, true),
        SimOutcome::HandedOver { device_type: DeviceType::Cpu, swapchain: SimSwapchain::PlainHwnd }
    );
    assert_eq!(
        simulate_prepare_on_idle(SimAdapterEnv::NonD3d12Fallback, CpuFirst::Auto, Policy::Automatic, None, true),
        SimOutcome::SoftwareDeferred
    );
}

#[test]
fn hardware_gpu_dcomp_failure_hands_over_hardware_on_plain_hwnd() {
    for dt in [DeviceType::DiscreteGpu, DeviceType::IntegratedGpu] {
        for mode in [CpuFirst::Gpu, CpuFirst::Auto] {
            assert_eq!(
                simulate_prepare_on_idle(SimAdapterEnv::Hardware(dt), mode, Policy::Automatic, None, false),
                SimOutcome::HandedOver { device_type: dt, swapchain: SimSwapchain::PlainHwnd },
                "{dt:?} under {mode:?} must keep hardware GPU on plain HWND when DirectComposition fails"
            );
            assert_eq!(
                simulate_prepare_on_idle(SimAdapterEnv::Hardware(dt), mode, Policy::Automatic, None, true),
                SimOutcome::HandedOver { device_type: dt, swapchain: SimSwapchain::DcompVisual },
                "{dt:?} under {mode:?} must keep DirectComposition when available"
            );
        }
    }
}

#[test]
fn visual_override_and_pinned_policy_preserve_dcomp_failure() {
    let visual = Some(Dx12SwapchainKind::DxgiFromVisual);
    for env in [
        SimAdapterEnv::Hardware(DeviceType::DiscreteGpu),
        SimAdapterEnv::NonD3d12Fallback,
        SimAdapterEnv::SoftwareOnly,
    ] {
        assert_eq!(
            simulate_prepare_on_idle(env, CpuFirst::Gpu, Policy::Automatic, visual, false),
            SimOutcome::DcompFailed,
            "WGPU_DX12_PRESENTATION_SYSTEM=visual must preserve DirectComposition failure for {env:?}"
        );
        for mode in [CpuFirst::Gpu, CpuFirst::Auto] {
            assert_eq!(
                simulate_prepare_on_idle(env, mode, Policy::Pinned, None, false),
                SimOutcome::DcompFailed,
                "Policy::Pinned must preserve DirectComposition failure for {env:?} under {mode:?}"
            );
        }
    }
    for env in [SimAdapterEnv::Hardware(DeviceType::DiscreteGpu), SimAdapterEnv::NonD3d12Fallback] {
        assert_eq!(
            simulate_prepare_on_idle(env, CpuFirst::Auto, Policy::Automatic, visual, false),
            SimOutcome::DcompFailed,
            "WGPU_DX12_PRESENTATION_SYSTEM=visual must preserve DirectComposition failure for {env:?} under Auto"
        );
    }
    assert_eq!(
        simulate_prepare_on_idle(SimAdapterEnv::SoftwareOnly, CpuFirst::Auto, Policy::Automatic, visual, false),
        SimOutcome::SoftwareDeferred
    );
}
